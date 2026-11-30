use super::*;

#[test]
fn parses_pinned_catalog() -> ContractResult<()> {
    let json = include_str!(
        "../../../../fixtures/codex-rust-v0.162.1/codex-rs/models-manager/models.json"
    );
    let catalog = CodexCatalog::parse(json)?;
    assert_eq!(catalog.models.len(), 11);
    assert!(catalog.find("gpt-6-sol").is_some());
    assert!(catalog.find("gpt-5.4").is_none());
    assert!(catalog.has_auto_review());
    Ok(())
}

#[test]
fn rejects_unknown_enum() {
    let err = CodexVisibility::from_raw("visibility", "banana").unwrap_err();
    assert_eq!(
        err,
        ContractParseError::UnknownEnum {
            field: "visibility",
            value: "banana".to_string(),
        }
    );
}

#[test]
fn every_model_is_api_supported_in_pin() -> ContractResult<()> {
    let json = include_str!(
        "../../../../fixtures/codex-rust-v0.162.1/codex-rs/models-manager/models.json"
    );
    let catalog = CodexCatalog::parse(json)?;
    assert!(catalog.models.iter().all(|m| m.supported_in_api));
    Ok(())
}
