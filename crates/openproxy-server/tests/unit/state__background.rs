#![allow(clippy::pedantic, clippy::wildcard_imports)]

use super::*;
use crate::background::BackgroundSupervisor;
use crate::background::client_contract::{
    ContractRefreshJob, ContractRefreshService, RefreshPolicy, RoundOutcome,
};
use openproxy_adapters::client_contract::ContractError;
use openproxy_adapters::upstream::CancellationToken;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Trabajo de fixture: cuenta su ronda sin tocar la red.
struct FixtureJob {
    name: &'static str,
    rounds: Arc<AtomicU64>,
}

impl ContractRefreshJob for FixtureJob {
    fn name(&self) -> &'static str {
        self.name
    }

    async fn refresh_round(
        &self,
        _cancel: &CancellationToken,
    ) -> Result<RoundOutcome, ContractError> {
        self.rounds.fetch_add(1, Ordering::Relaxed);
        Ok(RoundOutcome::Unchanged)
    }
}

/// Espera acotada a que el contador alcance el objetivo; falla en vez de
/// colgarse si la ronda nunca corre.
async fn wait_for(counter: &AtomicU64, target: u64) {
    for _ in 0..500 {
        if counter.load(Ordering::Relaxed) >= target {
            return;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    panic!("la ronda de arranque nunca se ejecutó");
}

/// El registro de producción arranca un refresher de contrato por
/// proveedor bajo el MISMO supervisor, cada uno con un único loop (sin
/// duplicados), y el shutdown los drena a los tres. Jobs de fixture: cero
/// llamadas al upstream.
#[tokio::test]
async fn the_three_contract_refreshers_start_under_one_supervisor_and_drain_on_shutdown() {
    let supervisor = BackgroundSupervisor::new();
    let policy = RefreshPolicy::default().with_interval(Duration::from_secs(3600));

    let mut services = Vec::new();
    let mut counters = Vec::new();
    for name in [
        "claude_code_profile",
        "codex_contract",
        "codebuddy_contract",
    ] {
        let rounds = Arc::new(AtomicU64::new(0));
        let service = Arc::new(ContractRefreshService::new(
            FixtureJob {
                name,
                rounds: Arc::clone(&rounds),
            },
            policy,
        ));
        assert!(
            service.spawn_under(&supervisor),
            "{name} debe arrancar bajo el supervisor"
        );
        services.push(service);
        counters.push(rounds);
    }

    // Una sola ronda de arranque por servicio: ningún loop duplicado.
    for counter in &counters {
        wait_for(counter, 1).await;
    }
    tokio::time::sleep(Duration::from_millis(30)).await;
    for counter in &counters {
        assert_eq!(
            counter.load(Ordering::Relaxed),
            1,
            "cada servicio ejecuta exactamente una ronda de arranque"
        );
    }

    // El shutdown drena los tres: ninguno queda en vuelo ni ronda de más.
    supervisor.shutdown_and_wait().await;
    for service in &services {
        assert!(
            !service.in_flight(),
            "la compuerta queda libre tras el drenaje"
        );
        assert_eq!(service.stats().rounds, 1);
        assert_eq!(service.stats().unchanged, 1);
        assert_eq!(service.stats().cancelled, 0);
        assert_eq!(service.stats().failures, 0);
    }
}
