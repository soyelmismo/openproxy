use super::ChargeState;

/// The cost column must never guess: the verdict comes from the durable
/// columns, and a marked row without a recorded amount stays unknown.
#[test]
fn test_charge_state_derives_only_from_durable_columns() {
    assert_eq!(
        ChargeState::derive(Some(14_600), true),
        ChargeState::Charged
    );
    // A non-credit key (or a drained balance) debits 0 and is still marked.
    assert_eq!(ChargeState::derive(Some(0), true), ChargeState::NotCharged);
    // Historical row: the debit ran before amounts were recorded.
    assert_eq!(ChargeState::derive(None, true), ChargeState::Unknown);
    // No debit ever ran for this row.
    assert_eq!(ChargeState::derive(None, false), ChargeState::NotCharged);
    assert_eq!(ChargeState::Charged.as_str(), "charged");
    assert_eq!(ChargeState::NotCharged.as_str(), "not_charged");
    assert_eq!(ChargeState::Unknown.as_str(), "unknown");
}
