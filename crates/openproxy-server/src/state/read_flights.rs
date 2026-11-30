//! Coalesce identical reads only while a response is in flight. No TTL or
//! retained response cache: a later request always reads a fresh DB snapshot.
use crate::error::ApiError;
use axum::{
    Json,
    body::Bytes,
    http::header,
    response::{IntoResponse, Response},
};
use openproxy_types::CoreError;
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};
use tokio::sync::OnceCell;

type Cell = OnceCell<Result<Bytes, CoreError>>;
#[derive(Default)]
pub struct ReadFlights {
    entries: parking_lot::Mutex<HashMap<String, Weak<Cell>>>,
}
impl ReadFlights {
    pub async fn json<T, F>(&self, key: String, query: F) -> Result<Response, ApiError>
    where
        T: serde::Serialize + Send + 'static,
        F: FnOnce() -> Result<Json<T>, ApiError> + Send + 'static,
    {
        let cell = {
            let mut entries = self.entries.lock();
            if let Some(cell) = entries.get(&key).and_then(Weak::upgrade) {
                cell
            } else {
                entries.retain(|_, value| value.strong_count() > 0);
                let cell = Arc::new(Cell::new());
                // Bound bookkeeping. Excess unique requests still run normally.
                if entries.len() < 1024 {
                    entries.insert(key, Arc::downgrade(&cell));
                }
                cell
            }
        };
        let bytes = cell
            .get_or_init(|| async move {
                crate::error::run_bulk_read_blocking(move || {
                    let value = query()?;
                    serde_json::to_vec(&value.0)
                        .map(Bytes::from)
                        .map_err(|e| ApiError(CoreError::Internal(format!("read JSON: {e}"))))
                })
                .await
                .map_err(|e| e.0)
            })
            .await
            .as_ref()
            .map_err(|e| ApiError(e.clone()))?
            .clone();
        Ok(([(header::CONTENT_TYPE, "application/json")], bytes).into_response())
    }

    /// Prune completed weak entries and shrink the map when occupancy drops below 25%.
    pub fn prune_and_shrink(&self) {
        let mut entries = self.entries.lock();
        entries.retain(|_, value| value.strong_count() > 0);
        if entries.len().saturating_mul(4) < entries.capacity() {
            entries.shrink_to_fit();
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/state__read_flights.rs"]
mod tests;
