//! Refresco del contrato Claude Code dentro del flujo común de contratos.
//!
//! El perfil se captura del CLI instalado contra el mock de loopback del
//! script (nunca contra auth real), se valida con los mismos guards que el hot
//! path y se persiste en el MISMO [`ContractStore`] que sirve `pin_request_contract`,
//! de modo que una generación activada aquí es visible de inmediato para las
//! peticiones. La captura nunca toca el fichero de perfil documentado: escribe
//! a un candidato scratch único y el store es el único que publica.
//!
//! El ciclo de vida (backoff, single-flight, cancelación) lo aporta
//! [`ContractRefreshService`]; aquí solo está la ronda.

use super::client_contract::{
    ContractRefreshJob, ContractRefreshService, DEFAULT_INTERVAL, RefreshPolicy, RoundOutcome,
};
use super::runner::run_refresh_round;
use openproxy_adapters::client_contract::{Candidate, ContractError, ContractStore};
use openproxy_adapters::spoofer::claude_code_profile::{
    ClaudeCodeProfile, capture_candidate, runtime,
};
use openproxy_adapters::upstream::CancellationToken;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncReadExt;

/// Margen por encima del timeout del script: si el proceso no acaba solo, la
/// ronda se descarta y el store conserva la generación buena.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(45);

/// Suelo de la cadencia: ningún valor explícito refresca más a menudo que esto.
const MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(300);

/// Exit code del script cuando el CLI `claude` no está instalado o su symlink está roto.
const CLI_MISSING_EXIT_CODE: i32 = 3;

/// Máximo de bytes de `stderr` retenidos en el diagnóstico de error.
const MAX_STDERR_BYTES: usize = 512;

/// Antigüedad mínima para barrer restos huérfanos de capturas previas.
const STALE_SCRATCH_AGE: Duration = Duration::from_secs(120);

struct ScratchDirGuard {
    path: PathBuf,
}

impl ScratchDirGuard {
    fn create(parent: &Path) -> Result<Self, ContractError> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = parent.join(format!("claude-profile-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir)
            .map_err(|error| ContractError::Rejected(format!("scratch de captura: {error}")))?;
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Resuelve el binario `claude` en `PATH` o `~/.local/bin/claude`, verificando
/// que exista y sea ejecutable (symlinks rotos devuelven `None`).
pub(crate) fn resolve_claude_cli() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("claude");
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let native = PathBuf::from(home)
            .join(".local")
            .join("bin")
            .join("claude");
        if is_executable_file(&native) {
            return Some(native);
        }
    }
    None
}

fn cleanup_stale_scratch(scratch: &Path) {
    let Ok(entries) = std::fs::read_dir(scratch) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let is_managed =
            name_str.starts_with("claude-profile-") || name_str.starts_with("claude-code-profile-");
        if !is_managed {
            continue;
        }
        let is_stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= STALE_SCRATCH_AGE);
        if is_stale {
            let path = entry.path();
            if path.is_dir() {
                let _ = std::fs::remove_dir_all(&path);
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

fn sanitize_stderr_tail(bytes: &[u8]) -> String {
    let start = bytes.len().saturating_sub(MAX_STDERR_BYTES);
    let tail = bytes.get(start..).unwrap_or(bytes);
    let text = String::from_utf8_lossy(tail);
    let mut out = String::new();
    let mut prev_space = false;
    for ch in text.chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if mapped == ' ' {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(mapped);
            prev_space = false;
        }
    }
    out.trim_end().to_string()
}

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn collect_bounded_stderr(guard: &mut AbortOnDrop<Vec<u8>>) -> Vec<u8> {
    match tokio::time::timeout(Duration::from_secs(2), &mut guard.0).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => Vec::new(),
        Err(_) => {
            guard.0.abort();
            Vec::new()
        }
    }
}

async fn read_bounded_stderr(stderr: Option<tokio::process::ChildStderr>) -> Vec<u8> {
    let Some(mut reader) = stderr else {
        return Vec::new();
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if let Some(slice) = chunk.get(..n) {
                    buf.extend_from_slice(slice);
                }
                if buf.len() > MAX_STDERR_BYTES * 2 {
                    let keep_from = buf.len().saturating_sub(MAX_STDERR_BYTES);
                    buf.drain(..keep_from);
                }
            }
        }
    }
    buf
}

/// La ronda de Claude Code: captura del CLI instalado a un candidato scratch y
/// commit en el store compartido.
///
/// La cancelación solo se observa mientras el proceso de captura vive. En
/// cuanto hay candidato, [`publish`] drena el commit hasta el final sobre
/// `spawn_blocking`, así que una parada del supervisor no puede dejar una
/// generación publicada a medias.
#[cfg(test)]
pub(crate) enum CliOverride {
    AutoDetect,
    Missing,
    Path(PathBuf),
}

pub struct ClaudeContractJob {
    script: PathBuf,
    scratch: PathBuf,
    store: Arc<ContractStore<ClaudeCodeProfile>>,
    #[cfg(test)]
    cli_override: CliOverride,
}

impl ClaudeContractJob {
    /// Construye el trabajo con el store del runtime global: **el mismo** que
    /// lee el hot path, así que no hay un segundo store desconectado.
    #[must_use]
    pub fn new() -> Self {
        let store = runtime().store_handle();
        let script = std::env::var_os("OPENPROXY_CLAUDE_CODE_PROFILE_CAPTURE_SCRIPT").map_or_else(
            || {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../scripts/capture-claude-code-profile.py")
            },
            PathBuf::from,
        );
        let scratch = std::env::var_os("OPENPROXY_CLAUDE_CODE_CAPTURE_SCRATCH").map_or_else(
            || runtime().store().root().join("capture-scratch"),
            PathBuf::from,
        );
        cleanup_stale_scratch(&scratch);
        Self {
            script,
            scratch,
            store,
            #[cfg(test)]
            cli_override: CliOverride::AutoDetect,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_config(
        script: PathBuf,
        scratch: PathBuf,
        store: Arc<ContractStore<ClaudeCodeProfile>>,
        cli_override: CliOverride,
    ) -> Self {
        Self {
            script,
            scratch,
            store,
            cli_override,
        }
    }

    /// El store compartido con el runtime global, solo para los tests de
    /// wiring de la factory: en producción nadie lo necesita y el hot path
    /// lee el store a través de [`runtime`].
    #[cfg(test)]
    #[must_use]
    pub fn store(&self) -> &Arc<ContractStore<ClaudeCodeProfile>> {
        &self.store
    }

    fn resolve_cli(&self) -> Option<PathBuf> {
        #[cfg(test)]
        match &self.cli_override {
            CliOverride::AutoDetect => {}
            CliOverride::Missing => return None,
            CliOverride::Path(path) => return Some(path.clone()),
        }
        resolve_claude_cli()
    }

    /// Ejecuta el script sobre un candidato scratch único y devuelve el
    /// candidato validado, o `Ok(None)` si el CLI `claude` no está instalado.
    ///
    /// El ejecutable es fijo y los argumentos no llevan credenciales: el script
    /// solo observa una petición contra su propio mock de loopback. El hijo
    /// lleva `kill_on_drop`, así que una cancelación no deja un CLI huérfano.
    async fn capture(&self) -> Result<Option<Candidate<ClaudeCodeProfile>>, ContractError> {
        let Some(cli_path) = self.resolve_cli() else {
            tracing::debug!(
                "Claude Code CLI not found in PATH or ~/.local/bin/claude; retaining last known good generation"
            );
            return Ok(None);
        };

        let scratch_for_cleanup = self.scratch.clone();
        let _ =
            tokio::task::spawn_blocking(move || cleanup_stale_scratch(&scratch_for_cleanup)).await;
        let round_guard = ScratchDirGuard::create(&self.scratch)?;
        let output = round_guard.path().join("claude-code-profile.json");

        let mut command = tokio::process::Command::new("python3");
        command
            .arg(&self.script)
            .arg("--cli")
            .arg(&cli_path)
            .arg("--output")
            .arg(&output)
            .arg("--timeout")
            .arg("30")
            .arg("--scratch")
            .arg(round_guard.path())
            .kill_on_drop(true)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());

        let mut child = command.spawn().map_err(|error| {
            ContractError::Rejected(format!("failed to spawn capture process: {error}"))
        })?;
        let mut stderr_task = AbortOnDrop(tokio::spawn(read_bounded_stderr(child.stderr.take())));

        let status = match tokio::time::timeout(CAPTURE_TIMEOUT, child.wait()).await {
            Ok(Ok(status)) => status,
            Ok(Err(error)) => {
                drop(child);
                let stderr_bytes = collect_bounded_stderr(&mut stderr_task).await;
                let tail = sanitize_stderr_tail(&stderr_bytes);
                return Err(ContractError::Rejected(format!(
                    "failed waiting for capture process: {error} (stderr: {tail})"
                )));
            }
            Err(_) => {
                drop(child);
                let stderr_bytes = collect_bounded_stderr(&mut stderr_task).await;
                let tail = sanitize_stderr_tail(&stderr_bytes);
                return Err(ContractError::Rejected(if tail.is_empty() {
                    "Claude Code profile capture timed out".to_string()
                } else {
                    format!("Claude Code profile capture timed out (stderr: {tail})")
                }));
            }
        };

        let stderr_bytes = collect_bounded_stderr(&mut stderr_task).await;
        if !status.success() {
            if status.code() == Some(CLI_MISSING_EXIT_CODE) {
                tracing::debug!(
                    "Claude Code CLI unavailable during capture (exit 3); retaining last known good generation"
                );
                return Ok(None);
            }
            let tail = sanitize_stderr_tail(&stderr_bytes);
            let code_desc = status
                .code()
                .map_or_else(|| "signal".to_string(), |c| c.to_string());
            return Err(ContractError::Rejected(if tail.is_empty() {
                format!("Claude Code profile capture failed (exit {code_desc})")
            } else {
                format!("Claude Code profile capture failed (exit {code_desc}): {tail}")
            }));
        }

        // El candidato pasa por los mismos guards que el hot path. Un perfil
        // inválido se descarta aquí y la generación buena sigue en pie.
        let bytes = tokio::fs::read(&output).await.map_err(|error| {
            ContractError::Rejected(format!("unreadable capture candidate: {error}"))
        })?;
        let candidate = capture_candidate(&bytes)
            .map_err(|error| ContractError::Rejected(format!("invalid candidate: {error}")))?;
        Ok(Some(candidate))
    }
}

impl Default for ClaudeContractJob {
    fn default() -> Self {
        Self::new()
    }
}

impl ContractRefreshJob for ClaudeContractJob {
    fn name(&self) -> &'static str {
        "claude_code_contract"
    }

    async fn refresh_round(
        &self,
        cancel: &CancellationToken,
    ) -> Result<RoundOutcome, ContractError> {
        run_refresh_round(&self.store, cancel, || self.capture()).await
    }
}

/// Cadencia del refresco de captura: por defecto seis horas, la misma que el
/// resto de contratos ([`DEFAULT_INTERVAL`]).
fn refresh_interval() -> Duration {
    refresh_interval_from(
        std::env::var("OPENPROXY_CLAUDE_CODE_PROFILE_REFRESH_SECS")
            .ok()
            .as_deref(),
    )
}

/// Cadencia efectiva a partir del valor crudo de la variable de entorno.
///
/// Función pura: los tests ejercen el parseo sin mutar el entorno global.
/// Ausente, vacía o inválida cae a la cadencia documentada de seis horas; un
/// valor explícito nunca baja del suelo de [`MIN_REFRESH_INTERVAL`].
fn refresh_interval_from(raw: Option<&str>) -> Duration {
    raw.and_then(|value| value.trim().parse::<u64>().ok())
        .map_or(DEFAULT_INTERVAL, |secs| {
            Duration::from_secs(secs).max(MIN_REFRESH_INTERVAL)
        })
}

/// El servicio productivo de Claude Code: store y runtime salen del global
/// ([`runtime`]), el MISMO que sirve el hot path de peticiones.
#[must_use]
pub fn claude_refresh_service() -> ContractRefreshService<ClaudeContractJob> {
    ContractRefreshService::new(
        ClaudeContractJob::new(),
        RefreshPolicy::default().with_interval(refresh_interval()),
    )
}

#[cfg(test)]
#[path = "../../tests/unit/background__claude_profile.rs"]
mod tests;
