use super::*;
use crate::repositories::AccountRepository;
use openproxy_core::accounts::Account;

struct OneKiroAccount;

fn kiro_account() -> Account {
    let mut account: Account = serde_json::from_value(serde_json::json!({
        "id": 7,
        "provider_id": "kiro",
        "label": "kiro-main",
        "priority": 1,
        "health_status": "healthy",
        "auth_type": "oauth",
        "email": "ops@example.com",
        "created_at": "2026-01-01T00:00:00Z"
    }))
    .expect("account");
    account.oauth_provider_specific = Some(
        r#"{"client_id":"cid-123","client_secret":"super-secret-value","region":"us-east-1"}"#
            .to_string()
            .into_boxed_str(),
    );
    account
}

impl AccountRepository for OneKiroAccount {
    fn list_accounts(
        &self,
        _provider: Option<&ProviderId>,
        _master_key: &db::MasterKey,
    ) -> Result<Vec<Account>, CoreError> {
        Ok(vec![kiro_account()])
    }
    fn create_account(
        &self,
        _master_key: &db::MasterKey,
        _input: openproxy_core::admin::CreateAccountInput,
    ) -> Result<AccountId, CoreError> {
        Err(CoreError::Internal(
            "not needed for the listing test".into(),
        ))
    }
    fn bulk_create_accounts(
        &self,
        _master_key: &db::MasterKey,
        _input: openproxy_core::admin::BulkCreateAccountsInput,
    ) -> Result<Vec<AccountId>, CoreError> {
        Err(CoreError::Internal(
            "not needed for the listing test".into(),
        ))
    }
    fn delete_account(&self, _id: AccountId) -> Result<(), CoreError> {
        Err(CoreError::Internal(
            "not needed for the listing test".into(),
        ))
    }
    fn set_account_health(
        &self,
        _id: AccountId,
        _health: openproxy_core::accounts::HealthStatus,
    ) -> Result<(), CoreError> {
        Err(CoreError::Internal(
            "not needed for the listing test".into(),
        ))
    }
    fn set_account_active(&self, _id: AccountId, _active: bool) -> Result<(), CoreError> {
        Err(CoreError::Internal(
            "not needed for the listing test".into(),
        ))
    }
    fn update_account_api_key(
        &self,
        _master_key: &db::MasterKey,
        _id: AccountId,
        _input: openproxy_core::admin::UpdateAccountApiKeyInput,
    ) -> Result<(), CoreError> {
        Err(CoreError::Internal(
            "not needed for the listing test".into(),
        ))
    }
    fn get_account_api_key(
        &self,
        _master_key: &db::MasterKey,
        _id: AccountId,
    ) -> Result<String, CoreError> {
        Err(CoreError::Internal(
            "not needed for the listing test".into(),
        ))
    }
    fn update_account_label(
        &self,
        _id: AccountId,
        _input: openproxy_core::admin::UpdateAccountLabelInput,
    ) -> Result<(), CoreError> {
        Err(CoreError::Internal(
            "not needed for the listing test".into(),
        ))
    }
    fn reorder_accounts(
        &self,
        _input: openproxy_core::admin::ReorderAccountsInput,
    ) -> Result<(), CoreError> {
        Err(CoreError::Internal(
            "not needed for the listing test".into(),
        ))
    }
}

/// Audit H-14: the account listing (dashboard refresh) must not disclose
/// the kiro OIDC client_secret in plaintext — only the explicit
/// secret-read endpoints may, behind audit_secret_read.
#[test]
fn kiro_client_secret_is_masked_in_the_listing() {
    let service = AccountService::new(std::sync::Arc::new(OneKiroAccount));
    let mk = db::MasterKey::generate().expect("mk");
    let listed = service.list(None, &mk).expect("list");
    assert_eq!(listed.len(), 1);
    let specific = listed[0]
        .oauth_provider_specific
        .as_deref()
        .expect("specific");
    assert!(
        !specific.contains("super-secret-value"),
        "client_secret must be masked: {specific}"
    );
    assert!(specific.contains("[REDACTED]"), "mask marker: {specific}");
    // Other fields survive.
    assert!(specific.contains("cid-123"), "client_id kept: {specific}");
}
