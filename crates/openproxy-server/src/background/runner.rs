//! Runner común y helpers de orquestación para rondas de refresco de contratos.
//!
//! Centraliza la frontera de adquisición cancelable vs. commit atómico (`publish`),
//! así como el patrón común de jobs basados en drivers de release (`ContractDriverJob`).

use std::future::Future;
use std::sync::Arc;

use openproxy_adapters::client_contract::{Candidate, ContractError, ContractStore};
use openproxy_adapters::upstream::CancellationToken;

use super::client_contract::{ContractRefreshJob, RoundOutcome, publish};

/// Orquesta una ronda de adquisición cancelable seguida de publicación atómica.
///
/// La adquisición observa `cancel` de forma `biased`; si se cancela antes de
/// completar la adquisición, devuelve `Ok(RoundOutcome::Cancelled)` sin tocar el store.
/// Si la adquisición produce `None`, devuelve `Ok(RoundOutcome::Unchanged)`.
/// Si produce `Some(candidate)`, cruza la frontera de commit y drena `publish`
/// hasta el final en `spawn_blocking` ignorando el token de cancelación.
pub async fn run_refresh_round<T, Fut>(
    store: &Arc<ContractStore<T>>,
    cancel: &CancellationToken,
    acquire: impl FnOnce() -> Fut,
) -> Result<RoundOutcome, ContractError>
where
    T: serde::Serialize + serde::de::DeserializeOwned + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<Option<Candidate<T>>, ContractError>>,
{
    let acquired = tokio::select! {
        biased;
        () = cancel.cancelled() => return Ok(RoundOutcome::Cancelled),
        acquired = acquire() => acquired?,
    };

    let Some(candidate) = acquired else {
        return Ok(RoundOutcome::Unchanged);
    };

    publish(store, candidate).await
}

/// Orquesta una ronda de captura o generación que produce un `Candidate<T>`
/// directo (o falla), con adquisición cancelable y publicación atómica.
pub async fn run_capture_round<T, Fut>(
    store: &Arc<ContractStore<T>>,
    cancel: &CancellationToken,
    capture: impl FnOnce() -> Fut,
) -> Result<RoundOutcome, ContractError>
where
    T: serde::Serialize + serde::de::DeserializeOwned + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<Candidate<T>, ContractError>>,
{
    let candidate = tokio::select! {
        biased;
        () = cancel.cancelled() => return Ok(RoundOutcome::Cancelled),
        acquired = capture() => acquired?,
    };

    publish(store, candidate).await
}

/// Helper para contratos cuyo driver expone `refresh(&self) -> Result<Option<Candidate<T>>, ContractError>`.
pub trait RefreshableDriver<T>: Send + Sync + 'static {
    fn refresh(&self) -> impl Future<Output = Result<Option<Candidate<T>>, ContractError>> + Send;
}

/// Trabajo genérico de refresco de contrato respaldado por un driver de release y un store tipado.
pub struct DriverContractJob<D, T> {
    name: &'static str,
    driver: Arc<D>,
    store: Arc<ContractStore<T>>,
}

impl<D, T> DriverContractJob<D, T> {
    #[must_use]
    pub fn new(name: &'static str, driver: Arc<D>, store: Arc<ContractStore<T>>) -> Self {
        Self {
            name,
            driver,
            store,
        }
    }

    #[must_use]
    pub fn driver(&self) -> &Arc<D> {
        &self.driver
    }

    #[must_use]
    pub fn store(&self) -> &Arc<ContractStore<T>> {
        &self.store
    }
}

impl<D, T> ContractRefreshJob for DriverContractJob<D, T>
where
    D: RefreshableDriver<T>,
    T: serde::Serialize + serde::de::DeserializeOwned + Clone + Send + Sync + 'static,
{
    fn name(&self) -> &'static str {
        self.name
    }

    async fn refresh_round(
        &self,
        cancel: &CancellationToken,
    ) -> Result<RoundOutcome, ContractError> {
        let driver = Arc::clone(&self.driver);
        run_refresh_round(
            &self.store,
            cancel,
            || async move { driver.refresh().await },
        )
        .await
    }
}

#[cfg(test)]
#[path = "../../tests/unit/background__runner.rs"]
mod tests;
