use crate::{PipelineRequest, PipelineResult};
use openproxy_types::TargetExecutionId;
use openproxy_types::combos::Combo;
use openproxy_types::error::CoreError;
use openproxy_types::ids::{ModelRowId, TraceId};
use std::collections::HashSet;
use std::sync::Arc;

#[derive(Debug)]
pub(crate) struct RaceOutcome {
    pub result: PipelineResult,
    pub failed_targets: HashSet<TargetExecutionId>,
    pub failed_models: HashSet<ModelRowId>,
}

pub(crate) struct RaceWaitHandle<T> {
    pub winner: Arc<parking_lot::Mutex<Option<T>>>,
    pub running: Arc<std::sync::atomic::AtomicUsize>,
    pub all_done: Arc<tokio::sync::Notify>,
    pub worker_tokens: Vec<openproxy_adapters::upstream::CancellationToken>,
    pub last_err: Arc<parking_lot::Mutex<Option<CoreError>>>,
    pub set: tokio::task::JoinSet<()>,
    pub abort_grace_ms: u64,
    pub default_err: CoreError,
}

pub(crate) async fn wait_for_race_winner<T>(handle: RaceWaitHandle<T>) -> Result<T, CoreError> {
    let RaceWaitHandle {
        winner,
        running,
        all_done,
        worker_tokens,
        last_err,
        set,
        abort_grace_ms,
        default_err,
    } = handle;
    loop {
        if let Some(result) = winner.lock().take() {
            for token in &worker_tokens {
                token.cancel();
            }
            spawn_graceful_drain(set, abort_grace_ms);
            return Ok(result);
        }
        if running.load(std::sync::atomic::Ordering::Acquire) == 0 {
            for token in &worker_tokens {
                token.cancel();
            }
            let err = last_err.lock().take().unwrap_or(default_err);
            return Err(err);
        }
        all_done.notified().await;
    }
}

pub(crate) fn spawn_graceful_drain(mut set: tokio::task::JoinSet<()>, abort_grace_ms: u64) {
    let grace = std::time::Duration::from_millis(abort_grace_ms.max(50));
    tokio::spawn(async move {
        let _ =
            tokio::time::timeout(grace, async { while set.join_next().await.is_some() {} }).await;
        set.abort_all();
    });
}

struct RaceContext {
    pipeline: crate::Pipeline,
    combo: Combo,
    queue: Arc<parking_lot::Mutex<std::collections::VecDeque<crate::context::ResolvedTarget>>>,
    winner: Arc<parking_lot::Mutex<Option<PipelineResult>>>,
    last_err: Arc<parking_lot::Mutex<Option<CoreError>>>,
    failed_targets: Arc<parking_lot::Mutex<HashSet<TargetExecutionId>>>,
    failed_models: Arc<parking_lot::Mutex<HashSet<ModelRowId>>>,
    running: Arc<std::sync::atomic::AtomicUsize>,
    all_done: Arc<tokio::sync::Notify>,
    race_size: u8,
    total_targets: u8,
}

pub(crate) struct WorkerDoneGuard {
    running: Arc<std::sync::atomic::AtomicUsize>,
    all_done: Arc<tokio::sync::Notify>,
    force_notify: bool,
}

impl WorkerDoneGuard {
    pub(crate) fn new(
        running: Arc<std::sync::atomic::AtomicUsize>,
        all_done: Arc<tokio::sync::Notify>,
    ) -> Self {
        Self {
            running,
            all_done,
            force_notify: false,
        }
    }

    pub(crate) fn mark_winner(&mut self) {
        self.force_notify = true;
    }
}

impl Drop for WorkerDoneGuard {
    fn drop(&mut self) {
        let prev = self
            .running
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        if self.force_notify || prev <= 1 || std::thread::panicking() {
            self.all_done.notify_one();
        }
    }
}

async fn execute_race_worker(mut req: PipelineRequest, ctx: RaceContext) {
    let mut _done_guard = WorkerDoneGuard::new(Arc::clone(&ctx.running), Arc::clone(&ctx.all_done));
    let Some(worker_token) = req.race_cancel.clone() else {
        return;
    };
    loop {
        if worker_token.is_cancelled() {
            return;
        }

        let target = ctx.queue.lock().pop_front();
        let Some(target) = target else {
            return;
        };

        req.trace_id = TraceId::new();
        req.race_cancelled = true;

        if worker_token.is_cancelled() {
            return;
        }

        let result = ctx
            .pipeline
            .execute_single(crate::SingleExecutionParams {
                req: req.clone(),
                combo: &ctx.combo,
                resolved_target: &target,
                attempt: 1,
                race_size: ctx.race_size,
                total_targets: ctx.total_targets,
                race_cancel: &worker_token,
            })
            .await;

        if (result.error.is_none() || req.has_stream_output())
            && req
                .stream_sink
                .as_ref()
                .is_none_or(crate::StreamSink::claim_result)
        {
            let mut w = ctx.winner.lock();
            if w.is_none() {
                *w = Some(result);
            }
            drop(w);
            _done_guard.mark_winner();
            return;
        }

        if let Some(e) = &result.error {
            *ctx.last_err.lock() = Some(e.clone());
            ctx.failed_targets
                .lock()
                .insert(TargetExecutionId::from_target(&target.target));
            if crate::pipeline::is_model_wide_failure(&target.target, e)
                && let Some(m) = target.target.model_row_id
            {
                ctx.failed_models.lock().insert(m);
            }
        }
    }
}

fn build_race_sink(
    original_sink: Option<&crate::race_sink::StreamSink>,
    num_workers: usize,
) -> (
    Arc<crate::race_sink::RaceSink>,
    Vec<openproxy_adapters::upstream::CancellationToken>,
    bool,
) {
    match original_sink {
        Some(crate::race_sink::StreamSink::Direct(tx)) => {
            let (sink, tokens) = crate::race_sink::RaceSink::new(tx.clone(), num_workers);
            (sink, tokens, false)
        }
        Some(crate::race_sink::StreamSink::Discard) | None => {
            // Preserve `Discard`/`None` on worker requests so `stream_outcomes`
            // materializes `final_response` for non-streaming callers without
            // failing with a synthetic 502 error.
            let (sink, tokens) = crate::race_sink::RaceSink::new_discard(num_workers);
            (sink, tokens, true)
        }
        Some(crate::race_sink::StreamSink::Race(_)) => {
            tracing::warn!("run_race: nested race stream sink, using discard race sink");
            let (sink, tokens) = crate::race_sink::RaceSink::new_discard(num_workers);
            (sink, tokens, false)
        }
    }
}

pub(crate) async fn run_race(
    pipeline: &crate::Pipeline,
    req: PipelineRequest,
    combo: &Combo,
    to_run: Vec<crate::context::ResolvedTarget>,
    race_size: u8,
) -> RaceOutcome {
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::Notify;

    let num_workers = race_size.min(to_run.len() as u8);
    if num_workers == 0 {
        return RaceOutcome {
            result: PipelineResult {
                status_code: 502,
                error: Some(CoreError::NoHealthyTargets(combo.id.0)),
                final_response: None,
                attempts: 0,
                usage_tuple: None,
            },
            failed_targets: HashSet::new(),
            failed_models: HashSet::new(),
        };
    }

    let total_targets = to_run.len() as u8;
    let queue = Arc::new(parking_lot::Mutex::new(VecDeque::from(to_run)));
    let last_err = Arc::new(parking_lot::Mutex::new(None));
    let failed_targets = Arc::new(parking_lot::Mutex::new(HashSet::new()));
    let failed_models = Arc::new(parking_lot::Mutex::new(HashSet::new()));
    let running = Arc::new(AtomicUsize::new(num_workers as usize));
    let all_done = Arc::new(Notify::new());
    let winner = Arc::new(parking_lot::Mutex::new(None));

    let mut set: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
    let (race_sink, worker_tokens, preserve_discard_sink) =
        build_race_sink(req.stream_sink.as_ref(), num_workers as usize);

    for (worker_idx, token) in worker_tokens.iter().enumerate() {
        let mut worker_req = req.clone();
        worker_req.stream_sink = if preserve_discard_sink {
            req.stream_sink.clone()
        } else {
            let handle = race_sink.handle(worker_idx);
            Some(crate::race_sink::StreamSink::Race(handle))
        };
        worker_req.race_cancel = Some(openproxy_adapters::upstream::CancellationToken::clone(
            token,
        ));

        let ctx = RaceContext {
            pipeline: pipeline.clone(),
            combo: combo.clone(),
            queue: Arc::clone(&queue),
            winner: Arc::clone(&winner),
            last_err: Arc::clone(&last_err),
            failed_targets: Arc::clone(&failed_targets),
            failed_models: Arc::clone(&failed_models),
            running: Arc::clone(&running),
            all_done: Arc::clone(&all_done),
            race_size,
            total_targets,
        };

        set.spawn(execute_race_worker(worker_req, ctx));
    }

    let default_err = CoreError::NoHealthyTargets(combo.id.0);

    let (result, failed_targets, failed_models) = match wait_for_race_winner(RaceWaitHandle {
        winner,
        running,
        all_done,
        worker_tokens,
        last_err,
        set,
        abort_grace_ms: pipeline.config.racing.abort_grace_ms,
        default_err,
    })
    .await
    {
        Ok(result) => (result, HashSet::new(), HashSet::new()),
        Err(err) => {
            let targets = std::mem::take(&mut *failed_targets.lock());
            let models = std::mem::take(&mut *failed_models.lock());
            (
                PipelineResult {
                    status_code: err.http_status(),
                    error: Some(err),
                    final_response: None,
                    attempts: race_size,
                    usage_tuple: None,
                },
                targets,
                models,
            )
        }
    };

    RaceOutcome {
        result,
        failed_targets,
        failed_models,
    }
}

#[cfg(test)]
#[path = "../tests/unit/racing.rs"]
mod tests;
