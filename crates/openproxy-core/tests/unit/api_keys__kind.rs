use super::*;

#[test]
fn normalize_accepts_only_the_two_kinds() {
    assert_eq!(normalize("personal").unwrap(), KIND_PERSONAL);
    assert_eq!(normalize(" customer ").unwrap(), KIND_CUSTOMER);
    assert!(normalize("admin").is_err());
    assert!(normalize("").is_err());
}

#[test]
fn checkout_keys_are_customers_by_creator() {
    assert_eq!(kind_for_creator("credits-checkout:ORD-1"), KIND_CUSTOMER);
    assert_eq!(kind_for_creator("admin"), KIND_PERSONAL);
}
