use super::*;

fn product() -> &'static str {
    include_str!("../../../../fixtures/codebuddy-extracted/product.json")
}

#[test]
fn parses_pinned_catalog() -> ContractResult<()> {
    let catalog = CodeBuddyCatalog::parse(product())?;
    assert_eq!(catalog.models.len(), 22);
    assert!(catalog.default_model().is_some());
    Ok(())
}

#[test]
fn vendor_counts_match_pin() -> ContractResult<()> {
    let catalog = CodeBuddyCatalog::parse(product())?;
    let count = |v: CodeBuddyVendor| catalog.models.iter().filter(|m| m.vendor == v).count();
    assert_eq!(count(CodeBuddyVendor::E), 12);
    assert_eq!(count(CodeBuddyVendor::F), 7);
    assert_eq!(count(CodeBuddyVendor::J), 2);
    assert_eq!(count(CodeBuddyVendor::I), 1);
    Ok(())
}

#[test]
fn rejects_unknown_vendor() {
    let err = CodeBuddyVendor::from_raw("z").unwrap_err();
    assert_eq!(
        err,
        ContractParseError::UnknownEnum {
            field: "vendor",
            value: "z".to_string(),
        }
    );
}

#[test]
fn reasoning_shapes_are_distinguished() -> ContractResult<()> {
    let catalog = CodeBuddyCatalog::parse(product())?;
    let shapes = catalog
        .models
        .iter()
        .filter_map(|m| m.reasoning.as_ref())
        .map(|r| r.shape)
        .collect::<std::collections::BTreeSet<_>>();
    assert!(shapes.contains(&CodeBuddyReasoningShape::Extended));
    assert!(shapes.contains(&CodeBuddyReasoningShape::Simple));
    Ok(())
}

#[test]
fn identity_is_not_activatable_from_metadata_alone() {
    let catalog = CodeBuddyCatalog::parse(product()).expect("catálogo válido");
    let contract = CodeBuddyContract {
        catalog,
        correspondence: super::super::PackageCommitCorrespondence::Unverified {
            reason: "el paquete npm no expone gitHead".to_string(),
        },
    };
    assert!(!contract.identity_activatable());
}
