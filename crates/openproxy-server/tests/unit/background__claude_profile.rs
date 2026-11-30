#![allow(clippy::pedantic, clippy::wildcard_imports)]

use super::*;

/// El default documentado es seis horas: ausente o inválido ya no cae al
/// `Duration::ZERO` que el suelo recortaba a cinco minutos, y un valor
/// explícito nunca baja del suelo.
#[test]
fn refresh_interval_defaults_to_six_hours_and_never_dips_below_the_floor() {
    assert_eq!(refresh_interval_from(None), DEFAULT_INTERVAL);
    assert_eq!(refresh_interval_from(Some("")), DEFAULT_INTERVAL);
    assert_eq!(refresh_interval_from(Some("no-numérico")), DEFAULT_INTERVAL);
    assert_eq!(refresh_interval_from(Some("120")), MIN_REFRESH_INTERVAL);
    assert_eq!(refresh_interval_from(Some("21600")), DEFAULT_INTERVAL);
    assert_eq!(
        refresh_interval_from(Some("7200")),
        Duration::from_secs(7200)
    );
}

/// La factory productiva usa el MISMO store que el runtime global que
/// sirve las peticiones: nunca un segundo store desconectado.
#[test]
fn the_claude_factory_reuses_the_global_store() {
    let service = claude_refresh_service();
    assert_eq!(service.job().name(), "claude_code_contract");
    assert!(
        Arc::ptr_eq(service.job().store(), &runtime().store_handle()),
        "el job debe commitear al store del runtime global"
    );
}
