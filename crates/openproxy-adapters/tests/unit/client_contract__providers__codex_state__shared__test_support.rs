#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::client_contract::{
    ContractError, ContractLimits, ContractTransport, FetchRequest, FetchResponse,
};

/// Transporte en memoria que responde desde un mapa de URL y registra las
/// peticiones observadas.
#[derive(Default)]
pub(crate) struct MapTransport {
    pub(crate) responses: Mutex<HashMap<String, FetchResponse>>,
    seen: Mutex<Vec<FetchRequest>>,
}

impl MapTransport {
    pub(crate) fn with(entries: Vec<(String, FetchResponse)>) -> Self {
        Self {
            responses: Mutex::new(entries.into_iter().collect()),
            seen: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn set(&self, url: String, response: FetchResponse) {
        self.responses.lock().unwrap().insert(url, response);
    }

    pub(crate) fn requests(&self) -> Vec<FetchRequest> {
        self.seen.lock().unwrap().clone()
    }
}

impl ContractTransport for MapTransport {
    fn fetch(
        &self,
        request: &FetchRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<FetchResponse, ContractError>> + Send + '_>,
    > {
        self.seen.lock().unwrap().push(request.clone());
        let response = self
            .responses
            .lock()
            .unwrap()
            .get(&request.url)
            .cloned()
            .unwrap_or(FetchResponse {
                status: 404,
                headers: Vec::new(),
                body: Vec::new(),
            });
        Box::pin(async move { Ok(response) })
    }
}

pub(crate) fn temp_dir(prefix: &str, name: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}-{name}-{stamp}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

pub(crate) fn fixture_bytes(relative: &str) -> Vec<u8> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    std::fs::read(root.join(relative)).unwrap_or_else(|error| panic!("fixture {relative}: {error}"))
}

pub(crate) fn limits() -> ContractLimits {
    ContractLimits {
        catalog_bytes: 8 * 1024 * 1024,
        source_bytes: 8 * 1024 * 1024,
        ..ContractLimits::default()
    }
}

pub(crate) fn ok_raw(bytes: &[u8]) -> FetchResponse {
    FetchResponse {
        status: 200,
        headers: Vec::new(),
        body: bytes.to_vec(),
    }
}

pub(crate) fn ok_json(body: &str) -> FetchResponse {
    ok_raw(body.as_bytes())
}

pub(crate) fn ok_etag_raw(body: &[u8]) -> FetchResponse {
    FetchResponse {
        status: 200,
        headers: vec![("etag".to_string(), "\"v1\"".to_string())],
        body: body.to_vec(),
    }
}

pub(crate) fn ok_etag_json(body: &str) -> FetchResponse {
    ok_etag_raw(body.as_bytes())
}
