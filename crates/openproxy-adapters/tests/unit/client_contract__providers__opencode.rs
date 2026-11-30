use super::*;

fn zen() -> &'static str {
    include_str!("../../../../fixtures/opencode-runtime/zen-models.json")
}

fn go() -> &'static str {
    include_str!("../../../../fixtures/opencode-runtime/go-models.json")
}

#[test]
fn catalogs_are_separate_and_typed() -> ContractResult<()> {
    let zen = OpenCodeCatalog::parse(OpenCodeSurface::Zen, zen())?;
    let go = OpenCodeCatalog::parse(OpenCodeSurface::Go, go())?;
    assert_eq!(zen.surface, OpenCodeSurface::Zen);
    assert_eq!(go.surface, OpenCodeSurface::Go);
    assert_eq!(zen.models.len(), 86);
    assert_eq!(go.models.len(), 39);
    Ok(())
}

#[test]
fn undocumented_models_are_not_guessed() -> ContractResult<()> {
    let zen = OpenCodeCatalog::parse(OpenCodeSurface::Zen, zen())?;
    assert_eq!(
        zen.route_family("gpt-6-sol"),
        OpenCodeRouteFamily::Responses
    );
    assert_eq!(
        zen.route_family("modelo-que-no-existe"),
        OpenCodeRouteFamily::Undocumented
    );
    assert!(!zen.undocumented().is_empty());
    Ok(())
}

#[test]
fn every_documented_route_has_a_known_family() {
    for (id, family, url) in OPENCODE_DOCUMENTED_ROUTES {
        assert_ne!(*family, OpenCodeRouteFamily::Undocumented);
        assert!(!id.is_empty());
        assert!(url.starts_with("https://opencode.ai/inference/"));
    }
}

#[test]
fn route_table_covers_most_of_zen() -> ContractResult<()> {
    let zen = OpenCodeCatalog::parse(OpenCodeSurface::Zen, zen())?;
    let documented = zen
        .models
        .iter()
        .filter(|m| zen.route_family(&m.id) != OpenCodeRouteFamily::Undocumented)
        .count();
    assert!(documented >= 80, "documentados: {documented}");
    Ok(())
}
