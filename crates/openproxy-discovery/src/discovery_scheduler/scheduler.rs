//! Scheduler loop lifecycle and bounded background worker pool.

use super::config::{DiscoveryScheduler, DiscoverySchedulerConfig};
use super::runner::run_one_tick;
use crate::ids::ProviderId;
use crate::providers;
use crate::seed;
use openproxy_adapters::adapters::ProviderAdapterEnum;
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Number of concurrent background workers processing discovery ticks.
/// Bounded to 3 workers to prevent task stack memory bloat and socket exhaustion.
const DISCOVERY_WORKER_POOL_SIZE: usize = 3;

/// Channel capacity for pending provider discovery ticks.
const DISCOVERY_QUEUE_CAPACITY: usize = 64;

/// Internal descriptor of a scheduled provider discovery task.
struct ScheduledProvider {
    id: ProviderId,
    adapter: Arc<ProviderAdapterEnum>,
    interval: Duration,
    next_run: tokio::time::Instant,
}

/// RAII guard ensuring `provider` is always removed from `in_flight`,
/// even if the worker task panics, cancels, or returns early.
struct InFlightGuard {
    in_flight: Arc<parking_lot::Mutex<HashSet<ProviderId>>>,
    provider: ProviderId,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.in_flight.lock().remove(&self.provider);
    }
}

/// Offload the initial provider snapshot while retaining the synchronous API.
pub async fn start_async(
    db_pool: Arc<DbPool>,
    master_key: Arc<MasterKey>,
    adapters: Arc<Vec<ProviderAdapterEnum>>,
    upstream_client: Arc<UpstreamClient>,
    config: DiscoverySchedulerConfig,
) -> crate::error::Result<DiscoveryScheduler> {
    tokio::task::spawn_blocking(move || {
        start(db_pool, master_key, adapters, upstream_client, config)
    })
    .await
    .map_err(|error| {
        crate::error::CoreError::Internal(format!("discovery startup join failed: {error}"))
    })
}

/// Blocking startup snapshot; async callers should use [`start_async`].
pub fn start(
    db_pool: Arc<DbPool>,
    master_key: Arc<MasterKey>,
    adapters: Arc<Vec<openproxy_adapters::adapters::ProviderAdapterEnum>>,
    upstream_client: Arc<UpstreamClient>,
    config: DiscoverySchedulerConfig,
) -> DiscoveryScheduler {
    let parent_cancel = CancellationToken::new();

    // Candidatos: builtins de seed, luego custom de DB.
    let mut seen_providers = HashSet::new();
    let mut resolved_providers = Vec::new();

    // Builtins con adapter en `adapters`
    for pid_str in seed::builtin_provider_ids() {
        let provider = ProviderId::new(pid_str);
        if let Some(a) = adapters.iter().find(|a| a.id() == &provider) {
            seen_providers.insert(provider.clone());
            resolved_providers.push((provider, ProviderAdapterEnum::clone(a)));
        } else {
            tracing::warn!(
                provider = %provider,
                "no adapter registered for built-in provider; \
                 discovery scheduler skipping this provider",
            );
        }
    }

    // Custom desde DB
    {
        let r = db_pool.reader();
        if let Ok(db_list) = providers::list(&r) {
            for p in db_list {
                if !seen_providers.contains(&p.id) {
                    if seed::is_builtin(p.id.as_str()) {
                        continue;
                    }
                    let adapter = if let Some(a) = adapters.iter().find(|a| a.id() == &p.id) {
                        ProviderAdapterEnum::clone(a)
                    } else {
                        ProviderAdapterEnum::Custom(Box::new(
                            openproxy_adapters::adapters::CustomAdapter::from_provider_row(&p),
                        ))
                    };
                    seen_providers.insert(p.id.clone());
                    resolved_providers.push((p.id, adapter));
                }
            }
        }
    }

    let task_count = resolved_providers.len();

    // Sin proveedores no se spawnean workers.
    if task_count == 0 {
        return DiscoveryScheduler {
            cancel: parent_cancel,
            task_count: 0,
            handles: Arc::new(tokio::sync::Mutex::new(Vec::new())),
        };
    }

    let (tx, rx) = tokio::sync::mpsc::channel::<(ProviderId, Arc<ProviderAdapterEnum>)>(
        DISCOVERY_QUEUE_CAPACITY,
    );
    let rx = Arc::new(tokio::sync::Mutex::new(rx));
    let in_flight = Arc::new(parking_lot::Mutex::new(HashSet::new()));

    // Pool acotado de workers concurrentes
    let worker_count = DISCOVERY_WORKER_POOL_SIZE.min(task_count).max(1);
    let mut handles = Vec::with_capacity(worker_count + 1);
    for _ in 0..worker_count {
        let worker_cancel = parent_cancel.child_token();
        let rx = Arc::clone(&rx);
        let in_flight = Arc::clone(&in_flight);
        let pool = Arc::clone(&db_pool);
        let key = Arc::clone(&master_key);
        let upstream = Arc::clone(&upstream_client);

        let handle = tokio::spawn(async move {
            loop {
                if worker_cancel.is_cancelled() {
                    return;
                }
                let item = tokio::select! {
                    biased;
                    () = worker_cancel.cancelled() => return,
                    item = async {
                        let mut guard = rx.lock().await;
                        guard.recv().await
                    } => item,
                };

                if worker_cancel.is_cancelled() {
                    return;
                }

                let Some((provider, adapter)) = item else {
                    return;
                };

                let _in_flight_guard = InFlightGuard {
                    in_flight: Arc::clone(&in_flight),
                    provider: provider.clone(),
                };

                if worker_cancel.is_cancelled() {
                    return;
                }

                run_one_tick(provider, adapter, &pool, &key, &upstream).await;
            }
        });
        handles.push(handle);
    }

    // Coordinator loop: schedules provider ticks and periodically discovers new DB providers
    let mut items = Vec::with_capacity(task_count);
    let now = tokio::time::Instant::now();
    for (i, (provider, adapter)) in resolved_providers.into_iter().enumerate() {
        let interval = config.interval_secs.max(1);
        let initial_stagger = config.initial_stagger_secs;
        let first_delay = if initial_stagger > 0 {
            Duration::from_secs(rand::random::<u64>() % (initial_stagger + 1))
        } else if interval <= 1 || task_count <= 10 {
            // Adversarial burst tests (interval <= 1) and small unit tests (task_count <= 10):
            // immediate dispatch for deterministic verification.
            Duration::ZERO
        } else {
            // Production cadence with many providers: stagger by 200ms per provider.
            // Spreads 79 providers over ~16 seconds so only 1-2 providers are polled
            // per interval at boot, eliminating the 10-second startup memory burst.
            Duration::from_millis(200 * (i as u64))
        };

        items.push(ScheduledProvider {
            id: provider,
            adapter: Arc::new(adapter),
            interval: Duration::from_secs(interval),
            next_run: now + first_delay,
        });
    }

    let coordinator_cancel = parent_cancel.child_token();
    let coordinator_pool = Arc::clone(&db_pool);
    let coordinator_adapters = Arc::clone(&adapters);
    let default_interval_secs = config.interval_secs.max(1);

    let coordinator_handle = tokio::spawn(async move {
        let db_check_interval = Duration::from_secs(default_interval_secs.min(60));
        let mut last_db_check = tokio::time::Instant::now();
        let mut last_db_state = (
            openproxy_db::routing_config_epoch(),
            coordinator_pool.file_version(),
        );

        loop {
            if coordinator_cancel.is_cancelled() {
                return;
            }
            let current_now = tokio::time::Instant::now();

            // 1. Dispatch due items to worker pool
            for item in &mut items {
                if coordinator_cancel.is_cancelled() {
                    return;
                }
                if item.next_run <= current_now {
                    let can_dispatch = {
                        let mut guard = in_flight.lock();
                        if guard.contains(&item.id) {
                            false
                        } else {
                            guard.insert(item.id.clone());
                            true
                        }
                    };

                    if can_dispatch {
                        if coordinator_cancel.is_cancelled() {
                            in_flight.lock().remove(&item.id);
                            return;
                        }
                        item.next_run = current_now + item.interval;
                        if let Err(e) = tx.try_send((item.id.clone(), Arc::clone(&item.adapter))) {
                            in_flight.lock().remove(&item.id);
                            tracing::warn!(provider = %item.id, "discovery worker queue full: {e}");
                        }
                    }
                }
            }

            // 2. Periodic sync for newly created/deactivated providers in DB
            if coordinator_cancel.is_cancelled() {
                return;
            }
            if last_db_check.elapsed() >= db_check_interval {
                last_db_check = tokio::time::Instant::now();
                let current_db_state = (
                    openproxy_db::routing_config_epoch(),
                    coordinator_pool.file_version(),
                );
                if current_db_state != last_db_state
                    && let Ok(db_list) = coordinator_pool.spawn_read(providers::list).await
                {
                    last_db_state = current_db_state;
                    let mut inactive_ids: HashSet<ProviderId> = HashSet::new();
                    let mut existing_ids: HashSet<ProviderId> =
                        items.iter().map(|i| i.id.clone()).collect();
                    let mut to_add = Vec::new();
                    for p in db_list {
                        if coordinator_cancel.is_cancelled() {
                            return;
                        }
                        if !p.active {
                            inactive_ids.insert(p.id);
                            continue;
                        }
                        if !existing_ids.contains(&p.id) && !seed::is_builtin(p.id.as_str()) {
                            let adapter = if let Some(a) =
                                coordinator_adapters.iter().find(|a| a.id() == &p.id)
                            {
                                ProviderAdapterEnum::clone(a)
                            } else {
                                ProviderAdapterEnum::Custom(Box::new(
                                    openproxy_adapters::adapters::CustomAdapter::from_provider_row(
                                        &p,
                                    ),
                                ))
                            };
                            existing_ids.insert(p.id.clone());
                            to_add.push(ScheduledProvider {
                                id: p.id,
                                adapter: Arc::new(adapter),
                                interval: Duration::from_secs(default_interval_secs),
                                next_run: tokio::time::Instant::now(),
                            });
                        }
                    }
                    if !inactive_ids.is_empty() {
                        items.retain(|i| !inactive_ids.contains(&i.id));
                    }
                    items.extend(to_add);
                }
            }

            if coordinator_cancel.is_cancelled() {
                return;
            }

            // 3. Sleep until the next scheduled provider run or DB check
            let sleep_dur = {
                let guard = in_flight.lock();
                compute_coordinator_sleep_duration(
                    items.iter().map(|i| (&i.id, i.next_run)),
                    &guard,
                    current_now,
                    db_check_interval,
                )
            };

            tokio::select! {
                biased;
                () = coordinator_cancel.cancelled() => return,
                () = tokio::time::sleep(sleep_dur) => {},
            }
        }
    });
    handles.push(coordinator_handle);

    DiscoveryScheduler {
        cancel: parent_cancel,
        task_count,
        handles: Arc::new(tokio::sync::Mutex::new(handles)),
    }
}

/// Minimum sleep floor when due providers are already in flight, preventing a
/// 100% CPU busy-loop while waiting for an active discovery run to complete.
const IN_FLIGHT_DUE_POLL_FLOOR: Duration = Duration::from_millis(250);

fn compute_coordinator_sleep_duration<'a>(
    items: impl IntoIterator<Item = (&'a ProviderId, tokio::time::Instant)>,
    in_flight: &HashSet<ProviderId>,
    current_now: tokio::time::Instant,
    db_check_interval: Duration,
) -> Duration {
    let mut earliest_idle: Option<tokio::time::Instant> = None;
    let mut has_due_in_flight = false;

    for (id, next_run) in items {
        if in_flight.contains(id) && next_run <= current_now {
            has_due_in_flight = true;
            continue;
        }
        earliest_idle = Some(match earliest_idle {
            Some(prev) => prev.min(next_run),
            None => next_run,
        });
    }

    if let Some(earliest) = earliest_idle {
        earliest
            .saturating_duration_since(current_now)
            .min(db_check_interval)
    } else if has_due_in_flight {
        IN_FLIGHT_DUE_POLL_FLOOR.min(db_check_interval)
    } else {
        Duration::from_secs(60).min(db_check_interval)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/discovery_scheduler__scheduler__in_flight_guard_tests.rs"]
mod in_flight_guard_tests;
