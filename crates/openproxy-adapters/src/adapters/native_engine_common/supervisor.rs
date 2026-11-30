use super::ipc::IpcWorkerClient;
use crate::adapters::CoreError;
use parking_lot::Mutex;
use std::{
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio::sync::mpsc as queue;
use tokio_util::sync::CancellationToken;

pub(crate) struct SupervisorJob<Req, Resp> {
    pub request: Option<Req>,
    pub reply: mpsc::SyncSender<Result<Option<Resp>, CoreError>>,
}

struct SupervisorManager<Req, Resp> {
    sender: queue::Sender<SupervisorJob<Req, Resp>>,
    cancel: CancellationToken,
    thread: std::thread::JoinHandle<()>,
}

pub(crate) struct ResidentWorker {
    pub client: IpcWorkerClient,
    resident_counter: &'static AtomicUsize,
}

impl ResidentWorker {
    pub fn new(client: IpcWorkerClient, resident_counter: &'static AtomicUsize) -> Self {
        resident_counter.fetch_add(1, Ordering::AcqRel);
        Self {
            client,
            resident_counter,
        }
    }
}

impl Drop for ResidentWorker {
    fn drop(&mut self) {
        self.resident_counter.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) struct EngineSupervisor<Req: 'static, Resp: 'static> {
    enabled: AtomicBool,
    pub resident: AtomicUsize,
    manager: Mutex<Option<SupervisorManager<Req, Resp>>>,
    label: &'static str,
    thread_name: &'static str,
    idle_env: &'static str,
    recv_timeout: Duration,
}

impl<Req: Send + 'static, Resp: Send + 'static> EngineSupervisor<Req, Resp> {
    pub const fn new(
        label: &'static str,
        thread_name: &'static str,
        idle_env: &'static str,
        recv_timeout: Duration,
    ) -> Self {
        Self {
            enabled: AtomicBool::new(false),
            resident: AtomicUsize::new(0),
            manager: Mutex::new(None),
            label,
            thread_name,
            idle_env,
            recv_timeout,
        }
    }

    pub fn is_available(&self) -> bool {
        self.resident.load(Ordering::Acquire) != 0
    }

    pub fn is_enabled(&self) -> bool {
        cfg!(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )) && self.enabled.load(Ordering::Acquire)
    }

    pub fn shutdown(&self) {
        self.enabled.store(false, Ordering::Release);
        let manager = self.manager.lock().take();
        if let Some(manager) = manager {
            manager.cancel.cancel();
            let _ = manager.thread.join();
        }
    }

    pub fn spawn_init_background(&self) {
        self.enabled.store(true, Ordering::Release);
    }

    pub fn idle_timeout(&self) -> Duration {
        let minutes = std::env::var(self.idle_env)
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| (1..=1440).contains(v))
            .unwrap_or(5);
        Duration::from_secs(minutes * 60)
    }

    pub fn submit<S, RunFn>(
        &'static self,
        request: Option<Req>,
        settings: S,
        run_job_fn: RunFn,
    ) -> Result<Option<Resp>, CoreError>
    where
        S: Send + Sync + 'static,
        RunFn: for<'a> Fn(
                &'a mut Option<ResidentWorker>,
                &'a S,
                Option<&'a Req>,
            )
                -> Pin<Box<dyn Future<Output = Result<Option<Resp>, CoreError>> + Send + 'a>>
            + Send
            + Sync
            + Copy
            + 'static,
    {
        let label = self.label;
        let (reply, receiver) = mpsc::sync_channel(1);
        {
            let mut manager = self.manager.lock();
            if !self.is_enabled() {
                return Err(CoreError::Internal(format!("{label} engine is disabled")));
            }
            if manager.as_ref().is_none_or(|m| m.sender.is_closed()) {
                *manager = Some(self.start_manager(settings, run_job_fn)?);
            }
            let sender = &manager
                .as_ref()
                .ok_or_else(|| CoreError::Internal(format!("{label} supervisor unavailable")))?
                .sender;
            sender
                .try_send(SupervisorJob { request, reply })
                .map_err(|e| CoreError::Internal(format!("{label} queue full or closed: {e}")))?;
        }
        receiver
            .recv_timeout(self.recv_timeout)
            .map_err(|e| CoreError::Internal(format!("{label} worker stopped or timed out: {e}")))?
    }

    fn start_manager<S, RunFn>(
        &'static self,
        settings: S,
        run_job_fn: RunFn,
    ) -> Result<SupervisorManager<Req, Resp>, CoreError>
    where
        S: Send + Sync + 'static,
        RunFn: for<'a> Fn(
                &'a mut Option<ResidentWorker>,
                &'a S,
                Option<&'a Req>,
            )
                -> Pin<Box<dyn Future<Output = Result<Option<Resp>, CoreError>> + Send + 'a>>
            + Send
            + Sync
            + Copy
            + 'static,
    {
        let label = self.label;
        let idle = self.idle_timeout();
        let (sender, receiver) = queue::channel(8);
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        let thread = std::thread::Builder::new()
            .name(self.thread_name.into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                match runtime {
                    Ok(runtime) => runtime
                        .block_on(self.supervise(receiver, token, settings, idle, run_job_fn)),
                    Err(e) => {
                        tracing::error!(error = %e, "Cannot start {label} supervisor runtime")
                    }
                }
            })
            .map_err(|e| CoreError::Internal(format!("Cannot start {label} supervisor: {e}")))?;
        Ok(SupervisorManager {
            sender,
            cancel,
            thread,
        })
    }

    pub async fn supervise<S, RunFn>(
        &'static self,
        mut receiver: queue::Receiver<SupervisorJob<Req, Resp>>,
        cancel: CancellationToken,
        settings: S,
        idle: Duration,
        run_job_fn: RunFn,
    ) where
        RunFn: for<'a> Fn(
            &'a mut Option<ResidentWorker>,
            &'a S,
            Option<&'a Req>,
        ) -> Pin<
            Box<dyn Future<Output = Result<Option<Resp>, CoreError>> + Send + 'a>,
        >,
    {
        let label = self.label;
        let mut resident: Option<ResidentWorker> = None;
        loop {
            let job = tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                job = tokio::time::timeout(idle, receiver.recv()) => match job {
                    Ok(Some(job)) => job,
                    Ok(None) => break,
                    Err(_) => {
                        if resident.is_some() {
                            tracing::info!("{label} idle timeout: stopping worker and releasing memory");
                            stop_resident_worker(&mut resident).await;
                        }
                        continue;
                    }
                }
            };
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                result = run_job_fn(&mut resident, &settings, job.request.as_ref()) => result,
            };
            if result.is_err() {
                stop_resident_worker(&mut resident).await;
            }
            let _ = job.reply.send(result);
        }
        stop_resident_worker(&mut resident).await;
    }
}

async fn stop_resident_worker(resident: &mut Option<ResidentWorker>) {
    if let Some(mut worker) = resident.take() {
        worker.client.stop().await;
    }
}

macro_rules! define_engine_lifecycle {
    (
        label: $label:literal,
        thread_name: $thread_name:literal,
        idle_env: $idle_env:literal,
        recv_timeout_secs: $recv_timeout_secs:expr,
        call_timeout_secs: $call_timeout_secs:expr,
        unavail_msg: $unavail_msg:literal,
        req_ty: $req_ty:ty,
        resp_ty: $resp_ty:ty,
        settings_ty: $settings_ty:ty,
        ensure_fn: $ensure_fn:path,
        client_ty: $client_ty:path
    ) => {
        static SUPERVISOR: $crate::adapters::native_engine_common::EngineSupervisor<
            $req_ty,
            $resp_ty,
        > = $crate::adapters::native_engine_common::EngineSupervisor::new(
            $label,
            $thread_name,
            $idle_env,
            std::time::Duration::from_secs($recv_timeout_secs),
        );

        /// Resident state, distinct from whether lazy inference is enabled.
        pub fn is_available() -> bool {
            SUPERVISOR.is_available()
        }

        pub fn is_enabled() -> bool {
            SUPERVISOR.is_enabled()
        }

        pub fn shutdown() {
            SUPERVISOR.shutdown();
        }

        /// Enable lazy inference; activating a provider does not download or load it.
        pub fn spawn_init_background() {
            SUPERVISOR.spawn_init_background();
        }

        /// Explicit warm-up for callers that need it.
        pub fn init(
            model: Option<&str>,
            tokenizer: Option<&str>,
            config: Option<&str>,
            threads: Option<usize>,
        ) -> Result<(), CoreError> {
            spawn_init_background();
            // A `ty` fragment can't be followed by a struct literal; alias it first.
            type EngineSettings = $settings_ty;
            submit(
                None,
                EngineSettings {
                    model: model.map(str::to_owned),
                    tokenizer: tokenizer.map(str::to_owned),
                    config: config.map(str::to_owned),
                    threads,
                },
            )?;
            Ok(())
        }

        fn submit(
            request: Option<$req_ty>,
            settings: $settings_ty,
        ) -> Result<Option<$resp_ty>, CoreError> {
            SUPERVISOR.submit(request, settings, run_job_boxed)
        }

        fn run_job_boxed<'a>(
            resident: &'a mut Option<$crate::adapters::native_engine_common::ResidentWorker>,
            settings: &'a $settings_ty,
            request: Option<&'a $req_ty>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Option<$resp_ty>, CoreError>> + Send + 'a>,
        > {
            Box::pin(run_job(resident, settings, request))
        }

        async fn run_job(
            resident: &mut Option<$crate::adapters::native_engine_common::ResidentWorker>,
            settings: &$settings_ty,
            request: Option<&$req_ty>,
        ) -> Result<Option<$resp_ty>, CoreError> {
            if resident.is_none() {
                $ensure_fn(settings).await?;
                let client = <$client_ty>::start(settings).await?;
                *resident = Some($crate::adapters::native_engine_common::ResidentWorker::new(
                    client.0,
                    &SUPERVISOR.resident,
                ));
            }
            let Some(request) = request else {
                return Ok(None);
            };
            let worker = resident
                .as_mut()
                .ok_or_else(|| CoreError::Internal($unavail_msg.into()))?;
            worker
                .client
                .call(request, std::time::Duration::from_secs($call_timeout_secs))
                .await
                .map(Some)
        }
    };
}
pub(crate) use define_engine_lifecycle;

#[cfg(test)]
macro_rules! define_supervisor_tests {
    ($req_ty:ty, $resp_ty:ty, $settings_ty:ty, $ignore_msg:literal) => {
        #[tokio::test]
        async fn supervisor_cancellation_closes_queue_without_loading() {
            let (sender, receiver) = tokio::sync::mpsc::channel(8);
            let cancel = tokio_util::sync::CancellationToken::new();
            cancel.cancel();
            SUPERVISOR
                .supervise(
                    receiver,
                    cancel,
                    <$settings_ty>::default(),
                    std::time::Duration::from_secs(300),
                    run_job_boxed,
                )
                .await;
            assert!(sender.is_closed());
        }

        #[test]
        fn queue_is_bounded_and_disconnected_replies_do_not_panic() {
            use $crate::adapters::native_engine_common::SupervisorJob as Job;
            let (sender, _receiver) = tokio::sync::mpsc::channel::<Job<$req_ty, $resp_ty>>(8);
            for _ in 0..8 {
                let (reply, _) = std::sync::mpsc::sync_channel(1);
                assert!(
                    sender
                        .try_send(Job {
                            request: None,
                            reply
                        })
                        .is_ok()
                );
            }
            let (reply, _) = std::sync::mpsc::sync_channel(1);
            assert!(
                sender
                    .try_send(Job {
                        request: None,
                        reply
                    })
                    .is_err()
            );
        }

        #[tokio::test]
        #[ignore = $ignore_msg]
        async fn idle_unloads_and_next_request_reloads() {
            use $crate::adapters::native_engine_common::SupervisorJob as Job;
            let (sender, receiver) = tokio::sync::mpsc::channel(8);
            let cancel = tokio_util::sync::CancellationToken::new();
            let token = cancel.clone();
            let supervisor = tokio::spawn(SUPERVISOR.supervise(
                receiver,
                token,
                <$settings_ty>::default(),
                std::time::Duration::from_millis(100),
                run_job_boxed,
            ));
            for _ in 0..2 {
                let (reply, response) = std::sync::mpsc::sync_channel(1);
                sender
                    .send(Job {
                        request: None,
                        reply,
                    })
                    .await
                    .unwrap();
                let result = tokio::task::spawn_blocking(move || response.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert!(result.is_ok(), "{result:?}");
                assert!(is_available());
                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    while is_available() {
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                })
                .await
                .unwrap();
            }
            cancel.cancel();
            supervisor.await.unwrap();
            assert!(sender.is_closed());
        }
    };
}
#[cfg(test)]
pub(crate) use define_supervisor_tests;
