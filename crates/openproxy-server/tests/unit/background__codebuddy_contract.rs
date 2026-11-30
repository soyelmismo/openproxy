#![allow(clippy::pedantic, clippy::wildcard_imports)]

use super::*;

/// La factory productiva lee el MISMO store y la MISMA cache que el
/// runtime global que sirve las peticiones: nunca un segundo store
/// desconectado.
#[tokio::test]
async fn the_codebuddy_factory_reuses_the_global_store_and_cache() {
    let service = codebuddy_refresh_service(UpstreamClient::new());
    assert_eq!(service.job().name(), "codebuddy_contract");
    let runtime = codebuddy_state::runtime();
    assert!(
        Arc::ptr_eq(service.job().store(), &runtime.store_handle()),
        "el job debe commitear al store del runtime global"
    );
    assert!(
        Arc::ptr_eq(service.job().driver().cache(), runtime.cache()),
        "el driver debe compartir la cache del runtime global"
    );
}
