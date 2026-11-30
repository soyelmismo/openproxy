use openproxy_db::DbPool;
use std::sync::Arc;

/// Background service: kill expired lots and stale orders, and self-audit the
/// ledger invariant once a minute. Any inconsistency is CRITICAL: money
/// appeared or vanished outside the matcher's transaction.
pub struct CreditsExpiryService {
    pub db_pool: Arc<DbPool>,
    pub interval: std::time::Duration,
}

impl crate::background::BackgroundService for CreditsExpiryService {
    fn name(&self) -> &'static str {
        "credits_expiry"
    }

    async fn run(&self, cancel: openproxy_adapters::upstream::CancellationToken) {
        let mut ticker = tokio::time::interval(self.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = ticker.tick() => {
                    let pool = Arc::clone(&self.db_pool);
                    match pool.spawn_write(|w| {
                        let lots = openproxy_db::credits_ledger::expire_due(w)?;
                        let orders = openproxy_core::credits::orders::expire_stale_orders(w)?;
                        let sweeps =
                            openproxy_core::credits::sweep_expired_minted_ciphertexts(w)?;
                        let audit = openproxy_db::credits_ledger::reconcile(w)?;
                        Ok((lots, orders, sweeps, audit))
                    }).await {
                        Ok((lots, orders, sweeps, audit)) => {
                            if lots > 0 || orders > 0 {
                                tracing::info!(lots, orders, "expired credit lots/orders");
                            }
                            if sweeps > 0 {
                                tracing::info!(sweeps, "expired minted-key deliveries (TTL)");
                            }
                            if !audit.is_consistent() {
                                tracing::error!(
                                    paid_orders = audit.paid_orders,
                                    topup_rows = audit.topup_rows,
                                    expected_units = audit.credited_expected_units,
                                    actual_units = audit.credited_actual_units,
                                    orphans = audit.orphans,
                                    "CRITICAL: credit ledger invariant violated"
                                );
                            }
                        }
                        Err(e) => tracing::warn!(error = %e, "credit expiry tick failed"),
                    }
                }
            }
        }
    }
}

/// Maintenance sweep: fully delete API keys idle for
/// [`SWEEP_IDLE_MONTHS`](openproxy_core::credits::sweep::SWEEP_IDLE_MONTHS).
/// Runs once a day; keys with a positive balance are swept too — a dead key
/// must not keep a balance on the books.
pub struct CreditsSweepService {
    pub db_pool: Arc<DbPool>,
    pub interval: std::time::Duration,
}

impl crate::background::BackgroundService for CreditsSweepService {
    fn name(&self) -> &'static str {
        "credits_sweep"
    }

    async fn run(&self, cancel: openproxy_adapters::upstream::CancellationToken) {
        let mut ticker = tokio::time::interval(self.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = ticker.tick() => {
                    let pool = Arc::clone(&self.db_pool);
                    match pool.spawn_write(|w| {
                        openproxy_core::credits::sweep::sweep_idle_keys(w, 500)
                    }).await {
                        Ok(swept) => {
                            if !swept.is_empty() {
                                let dead_units: i64 = swept.iter().map(|k| k.balance_units).sum();
                                tracing::info!(
                                    swept = swept.len(),
                                    dead_balance_units = dead_units,
                                    ids = ?swept.iter().map(|k| k.id).collect::<Vec<_>>(),
                                    "swept idle api keys"
                                );
                            }
                        }
                        Err(e) => tracing::warn!(error = %e, "credits sweep tick failed"),
                    }
                }
            }
        }
    }
}
