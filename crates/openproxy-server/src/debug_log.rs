//! In-memory ring buffer of recent `tracing` events, exposed to the dashboard
//! via `GET /admin/debug/logs`.
//!
//! The `usage` table only stores per-request `error_msg`, not the broader
//! `tracing`-level context (discovery skips, OAuth refresh failures, race
//! cancellation reasons) that goes to stdout where the operator cannot read it.
//! [`init`] installs a `tracing_subscriber::Layer` that captures `WARN`/`ERROR`
//! (optionally `INFO`) into a bounded `VecDeque`; the dashboard polls
//! `?since=N` and offers a "Copy all" action over the visible subset.
//!
//! - In-memory only: high-volume events do not belong in SQLite. 1000 entries ×
//!   ~500 B ≈ 500 KB worst case.
//! - Bounded `VecDeque`: newest pushed to the back, oldest evicted when full,
//!   each with a monotonic `seq` so the frontend can poll incrementally.
//! - Span context extraction pulls `request_id`/`trace_id` so events correlate
//!   with usage rows.
//! - No redaction here: the layer captures the post-`tracing` formatted message
//!   and the pipeline already redacts before logging (see `redact.rs`);
//!   `cost::redact_error_msg` is available if a caller ever logs a raw secret.

use std::collections::VecDeque;
use std::sync::{Arc, LazyLock, OnceLock};

use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::Serialize;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::{Layer, layer::Context};

/// Maximum entries kept; older ones are evicted. 1000 × ~500 B ≈ 500 KB.
const BUFFER_CAPACITY: usize = 1000;
const FILE_LOG_CAPACITY: usize = 1000;
const FILE_WRITE_BUF_INIT_CAP: usize = 8 * 1024;
const FILE_WRITE_BUF_MAX_RETAINED: usize = 128 * 1024;

/// A single captured tracing event, serialized to the dashboard via
/// `GET /admin/debug/logs`.
#[derive(Debug, Clone, Serialize)]
pub struct DebugLogEntry {
    /// Monotonic sequence number; the frontend polls `?since=N` for `seq > N`.
    pub seq: u64,
    /// UTC timestamp, serialized as ISO-8601.
    pub timestamp: DateTime<Utc>,
    /// `WARN`, `ERROR`, `INFO`, etc.
    pub level: &'static str,
    /// Tracing target (usually a module path, e.g. `openproxy_core::pipeline`).
    pub target: String,
    /// Post-`tracing` formatted message; the pipeline redacts before logging.
    pub message: String,
    /// `request_id` from the span/event context, for correlating with usage rows.
    pub request_id: Option<String>,
    /// `trace_id` from the span/event context.
    pub trace_id: Option<String>,
    /// Slash-separated span hierarchy, e.g. `execute_single/dispatch_upstream_streaming`.
    pub span_path: Option<String>,
}

/// The global ring buffer. Initialized once via [`init`] (called from
/// `telemetry::init`); accessed via [`snapshot`] and [`snapshot_since`].
static DEBUG_LOG_BUFFER: LazyLock<Mutex<DebugLogBuffer>> =
    LazyLock::new(|| Mutex::new(DebugLogBuffer::new()));
static FILE_LOG_SENDER: OnceLock<mpsc::Sender<Arc<DebugLogEntry>>> = OnceLock::new();

/// Internal struct holding the VecDeque + the monotonic seq counter.
struct DebugLogBuffer {
    entries: VecDeque<Arc<DebugLogEntry>>,
    next_seq: u64,
}

impl DebugLogBuffer {
    fn new() -> Self {
        Self {
            entries: VecDeque::with_capacity(BUFFER_CAPACITY),
            next_seq: 1,
        }
    }

    fn push(&mut self, mut entry: DebugLogEntry) -> Arc<DebugLogEntry> {
        entry.seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        if self.entries.len() >= BUFFER_CAPACITY {
            self.entries.pop_front();
        }
        let arc = Arc::new(entry);
        self.entries.push_back(Arc::clone(&arc));
        arc
    }
}

fn resolve_debug_log_path() -> std::path::PathBuf {
    let home = std::env::var("HOME")
        .ok()
        .or_else(|| std::env::var("USERPROFILE").ok())
        .unwrap_or_else(|| ".".to_string());
    std::path::PathBuf::from(home)
        .join(".openproxy")
        .join("debug.log")
}

/// (Re)open the debug log truncated with owner-only permissions. Shared by
/// the 12 h tick and the size-cap rotation paths.
async fn reopen_debug_log(path: &std::path::Path) -> Option<tokio::fs::File> {
    let Ok(file) = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .await
    else {
        return None;
    };
    // ROOT FIX (audit A6-04): the debug log is written with the default
    // umask (0644/0666 — verified) and can carry WARN/ERROR payloads
    // from the money path. Tighten it to owner-only, like the master
    // key file, on every (re)open including the 12 h rotation.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = file.metadata().await {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() & 0o600);
            let _ = tokio::fs::set_permissions(path, perms).await;
        }
    }
    Some(file)
}

fn spawn_file_logger_task(
    path: std::path::PathBuf,
    mut rx: mpsc::Receiver<Arc<DebugLogEntry>>,
    max_bytes: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Some(parent) = path.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }

        let Some(mut file) = reopen_debug_log(&path).await else {
            return;
        };

        let mut written_since_rotation: u64 = 0;
        let mut dirty = false;
        let mut write_buf: Vec<u8> = Vec::with_capacity(FILE_WRITE_BUF_INIT_CAP);
        let mut rotation_interval = tokio::time::interval(std::time::Duration::from_hours(12));
        rotation_interval.tick().await;
        let mut flush_interval = tokio::time::interval(std::time::Duration::from_secs(2));
        flush_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        flush_interval.tick().await;

        loop {
            tokio::select! {
                _ = rotation_interval.tick() => {
                    if dirty {
                        let _ = file.flush().await;
                        dirty = false;
                    }
                    written_since_rotation = 0;
                    if let Some(new_file) = reopen_debug_log(&path).await {
                        file = new_file;
                    }
                }
                _ = flush_interval.tick() => {
                    if dirty {
                        let _ = file.flush().await;
                        dirty = false;
                    }
                }
                msg_opt = rx.recv() => {
                    match msg_opt {
                        Some(entry) => {
                            let mut batch = Vec::with_capacity(50);
                            batch.push(entry);
                            while batch.len() < 50 {
                                match rx.try_recv() {
                                    Ok(e) => batch.push(e),
                                    Err(_) => break,
                                }
                            }
                            // Security (audit H-12): rotate on SIZE, not only
                            // on the 12 h tick — the warn loop that fills the
                            // shared disk is bounded by this cap. Accumulate
                            // each batch into a single reusable buffer so the
                            // common path issues 1 write_all per batch while
                            // still rotating before any single line overflows
                            // `max_bytes`.
                            write_buf.clear();
                            for item in batch {
                                let start = write_buf.len();
                                if serde_json::to_writer(&mut write_buf, item.as_ref()).is_err() {
                                    write_buf.truncate(start);
                                    continue;
                                }
                                write_buf.push(b'\n');
                                let line_len = write_buf.len() - start;
                                let projected = written_since_rotation
                                    .saturating_add(write_buf.len() as u64);
                                if projected > max_bytes {
                                    if start > 0 {
                                        let _ = file.write_all(&write_buf[..start]).await;
                                        dirty = true;
                                    }
                                    if dirty {
                                        let _ = file.flush().await;
                                        dirty = false;
                                    }
                                    if let Some(new_file) = reopen_debug_log(&path).await {
                                        file = new_file;
                                        written_since_rotation = 0;
                                    }
                                    write_buf.copy_within(start.., 0);
                                    write_buf.truncate(line_len);
                                }
                            }
                            if !write_buf.is_empty() {
                                let _ = file.write_all(&write_buf).await;
                                written_since_rotation = written_since_rotation
                                    .saturating_add(write_buf.len() as u64);
                                dirty = true;
                                write_buf.clear();
                            }
                            if write_buf.capacity() > FILE_WRITE_BUF_MAX_RETAINED {
                                write_buf.shrink_to(FILE_WRITE_BUF_MAX_RETAINED);
                            }
                        }
                        None => {
                            if dirty {
                                let _ = file.flush().await;
                            }
                            break;
                        }
                    }
                }
            }
        }
    })
}

/// Initialize the global ring buffer. Must be called once at startup from
/// `telemetry::init`, before any [`DebugLogLayer`] is installed. Idempotent.
pub fn init(config: &openproxy_core::config::LoggingConfig) {
    let _ = &*DEBUG_LOG_BUFFER;
    // Security (audit H-12): the file writer used to be unconditional and
    // unbounded (rotation by 12 h wall clock only). It is now an explicit
    // opt-out, and the writer enforces a byte cap between rotations so a
    // warn loop cannot fill the disk SQLite shares.
    if !config.debug_log_enabled || config.debug_log_max_bytes == 0 {
        return;
    }
    let _ = FILE_LOG_SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Arc<DebugLogEntry>>(FILE_LOG_CAPACITY);
        let path = resolve_debug_log_path();
        spawn_file_logger_task(path, rx, config.debug_log_max_bytes);
        tx
    });
}

/// Snapshot all entries, insertion order (oldest first) — the dashboard's initial fetch.
pub fn snapshot() -> Vec<DebugLogEntry> {
    let entries: Vec<Arc<DebugLogEntry>> = {
        let guard = DEBUG_LOG_BUFFER.lock();
        guard.entries.iter().cloned().collect()
    };
    entries.into_iter().map(|e| (*e).clone()).collect()
}

/// Snapshot entries with `seq > since` — the dashboard's polling fetch.
pub fn snapshot_since(since: u64) -> Vec<DebugLogEntry> {
    let entries: Vec<Arc<DebugLogEntry>> = {
        let guard = DEBUG_LOG_BUFFER.lock();
        guard
            .entries
            .iter()
            .filter(|e| e.seq > since)
            .cloned()
            .collect()
    };
    entries.into_iter().map(|e| (*e).clone()).collect()
}

/// Highest `seq` in the buffer: what the frontend passes as `since` next poll.
pub fn latest_seq() -> u64 {
    let guard = DEBUG_LOG_BUFFER.lock();
    guard.entries.back().map_or(0, |e| e.seq)
}

/// Clear the buffer (`POST /admin/debug/clear`) for "reproduce then capture".
pub fn clear() {
    let mut guard = DEBUG_LOG_BUFFER.lock();
    guard.entries.clear();
    guard.next_seq = 1;
}

/// A `tracing_subscriber::Layer` capturing every event into the global ring
/// buffer. Installed by `telemetry::init` alongside `fmt::layer()`.
pub struct DebugLogLayer;

impl<S> Layer<S> for DebugLogLayer
where
    S: Subscriber,
    for<'lookup> S: tracing_subscriber::registry::LookupSpan<'lookup>,
{
    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        // Capture the level, target, and timestamp.
        let level = event.metadata().level().as_str();
        let target = event.metadata().target().to_string();
        let timestamp = Utc::now();

        // The visitor also opportunistically extracts `request_id`/`trace_id`
        // when set on the event itself rather than on a parent span.
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        // Extract the fields we care about BEFORE calling
        // `into_message()` (which consumes the visitor).
        let request_id = visitor.request_id.take();
        let trace_id = visitor.trace_id.take();
        let raw_message = visitor.into_message();
        let message = openproxy_core::cost::redact_error_msg(&raw_message);

        // `event_scope` iterates from the current span up through all parents,
        // so the resulting path is slash-separated.
        //
        // request_id/trace_id are NOT read from span fields: reading stored
        // values (`SpanRef::values()` + a custom `Visit`) is unstable across
        // tracing-subscriber 0.3.x. The pipeline instead stamps them on each
        // `tracing::event!` call (`info!(request_id = %rid, …)`), which
        // `MessageVisitor` captures from the event's own fields.
        let mut span_path = String::new();
        if let Some(scope) = ctx.event_scope(event) {
            for span in scope.from_root() {
                if !span_path.is_empty() {
                    span_path.push('/');
                }
                span_path.push_str(span.name());
            }
        }
        let span_path = (!span_path.is_empty()).then_some(span_path);

        let entry = DebugLogEntry {
            seq: 0, // filled in by `push`
            timestamp,
            level,
            target,
            message,
            request_id,
            trace_id,
            span_path,
        };

        // Push into the global buffer.
        let file_entry = {
            let mut guard = DEBUG_LOG_BUFFER.lock();
            guard.push(entry)
        };

        // Push to the file log task.
        if let Some(tx) = FILE_LOG_SENDER.get() {
            let _ = tx.try_send(file_entry);
        }
    }
}

/// Visit the event's fields to build a human-readable message: the `tracing`
/// macro formats fields as `name=value` pairs, with the special `"message"`
/// field as the primary text. Also extracts `request_id`/`trace_id` when set
/// directly on the event (span-level ones are not available — see `on_event`).
#[derive(Default)]
struct MessageVisitor {
    parts: String,
    message: Option<String>,
    request_id: Option<String>,
    trace_id: Option<String>,
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let name = field.name();
        // `%value` syntax routes through `DisplayValue`, whose `Debug` wraps the
        // string in quotes; strip them so the value matches what the caller passed.
        match name {
            "message" => {
                let value_str = format!("{value:?}");
                self.message = Some(strip_debug_quotes(&value_str).to_string());
            }
            "request_id" => {
                if self.request_id.is_none() {
                    let value_str = format!("{value:?}");
                    self.request_id = Some(strip_debug_quotes(&value_str).to_string());
                }
            }
            "trace_id" => {
                if self.trace_id.is_none() {
                    let value_str = format!("{value:?}");
                    self.trace_id = Some(strip_debug_quotes(&value_str).to_string());
                }
            }
            _ => {
                if !self.parts.is_empty() {
                    self.parts.push(' ');
                }
                self.parts.push_str(name);
                self.parts.push('=');
                let _ = std::fmt::Write::write_fmt(&mut self.parts, format_args!("{value:?}"));
            }
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        let name = field.name();
        match name {
            "message" => self.message = Some(value.to_string()),
            "request_id" => {
                if self.request_id.is_none() {
                    self.request_id = Some(value.to_string());
                }
            }
            "trace_id" => {
                if self.trace_id.is_none() {
                    self.trace_id = Some(value.to_string());
                }
            }
            _ => {
                if !self.parts.is_empty() {
                    self.parts.push(' ');
                }
                self.parts.push_str(name);
                self.parts.push('=');
                self.parts.push_str(value);
            }
        }
    }
}

/// Strip surrounding quotes from a `{:?}`-formatted string: the `%value` syntax
/// emits `DisplayValue`, whose `Debug` quotes the string (`"req-abc123"` →
/// `req-abc123`). Best-effort: returns the input unchanged unless it both
/// starts and ends with a quote.
fn strip_debug_quotes(s: &str) -> &str {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

impl MessageVisitor {
    fn into_message(self) -> String {
        match (self.message, !self.parts.is_empty()) {
            (Some(mut msg), true) => {
                msg.push_str("  ");
                msg.push_str(&self.parts);
                msg
            }
            (Some(msg), false) => msg,
            (None, true) => self.parts,
            (None, false) => "(no fields)".to_string(),
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/debug_log.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/debug_log__size_cap_tests.rs"]
mod size_cap_tests;
