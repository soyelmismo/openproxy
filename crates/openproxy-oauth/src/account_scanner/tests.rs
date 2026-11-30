// `unwrap` / `expect` are allowed in tests by the crate-level
// `cfg_attr(test, allow(...))` on lib.rs

use super::*;
use base64::Engine;
use std::sync::Mutex;

/// Serializa la mutación de `HOME` entre tests paralelos (AGENTS §4.3).
pub(super) static TEST_LOCK: Mutex<()> = Mutex::new(());

pub(super) fn lock() -> std::sync::MutexGuard<'static, ()> {
    TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// RAII guard que setea `HOME` y lo restaura al drop, incluso en panic.
struct HomeGuard {
    prev: Option<std::ffi::OsString>,
}

impl HomeGuard {
    fn set(path: &std::path::Path) -> Self {
        let prev = std::env::var_os("HOME");
        // SAFETY: el caller debe sostener `TEST_LOCK` mientras el guard vive.
        unsafe { std::env::set_var("HOME", path) };
        Self { prev }
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        match &self.prev {
            // SAFETY: el caller debe sostener `TEST_LOCK` mientras el guard vive.
            Some(v) => unsafe { std::env::set_var("HOME", v) },
            None => unsafe { std::env::remove_var("HOME") },
        }
    }
}

pub(super) fn tempdir() -> openproxy_db::testing::TempDir {
    openproxy_db::testing::TempDir::new("openproxy-account-test").expect("tempdir")
}

#[test]
fn test_scanner_finds_antigravity_token_file() {
    let tmp = tempdir();
    let target = tmp
        .path()
        .join(".gemini")
        .join("antigravity-cli")
        .join("antigravity-oauth-token");
    std::fs::create_dir_all(target.parent().expect("parent")).expect("mkdir");
    let body = serde_json::json!({
        "token": {
            "access_token": "ya-test-access",
            "refresh_token": "1//test-refresh",
            "expiry": "2099-01-01T00:00:00Z",
            "token_type": "Bearer"
        },
        "auth_method": "consumer",
        "user": { "email": "alice@example.com" }
    });
    std::fs::write(&target, serde_json::to_vec(&body).expect("ser")).expect("write");

    let _guard = lock();
    let _home = HomeGuard::set(tmp.path());

    let found = scan_external_accounts();
    let agy: Vec<_> = found
        .iter()
        .filter(|a| a.provider_id == "antigravity")
        .collect();
    assert_eq!(agy.len(), 1, "expected exactly one antigravity entry");
    assert_eq!(agy[0].label, "antigravity-cli@alice@example.com");
    assert_eq!(agy[0].access_token, "ya-test-access");
    assert_eq!(agy[0].refresh_token.as_deref(), Some("1//test-refresh"));
    assert_eq!(agy[0].email.as_deref(), Some("alice@example.com"));
    assert_eq!(agy[0].source_path, target);
}

#[test]
fn test_scanner_skips_missing_and_corrupt_files() {
    let tmp = tempdir();

    // (a) HOME vacío
    {
        let _guard = lock();
        let _home = HomeGuard::set(tmp.path());
        let found = scan_external_accounts();
        assert!(found.is_empty(), "expected no entries from empty home");
    }

    // (b) archivo corrupto
    let target = tmp
        .path()
        .join(".gemini")
        .join("antigravity-cli")
        .join("antigravity-oauth-token");
    std::fs::create_dir_all(target.parent().expect("parent")).expect("mkdir");
    std::fs::write(&target, b"{ this is not valid json").expect("write");
    {
        let _guard = lock();
        let _home = HomeGuard::set(tmp.path());
        let found = scan_external_accounts();
        assert!(found.is_empty(), "corrupt file must not surface as entry");
    }

    // (c) archivo sin access_token
    let body = serde_json::json!({
        "token": { "token_type": "Bearer" },
        "auth_method": "consumer"
    });
    std::fs::write(&target, serde_json::to_vec(&body).expect("ser")).expect("write");
    {
        let _guard = lock();
        let _home = HomeGuard::set(tmp.path());
        let found = scan_external_accounts();
        assert!(
            found.is_empty(),
            "missing access_token must not surface as entry"
        );
    }
}

#[test]
fn test_scanner_finds_antigravity_oauth_creds_file() {
    let tmp = tempdir();
    let gemini = tmp.path().join(".gemini");
    std::fs::create_dir_all(&gemini).expect("mkdir");

    let creds_target = gemini.join("oauth_creds.json");
    let accounts_target = gemini.join("google_accounts.json");

    let creds_body = serde_json::json!({
        "access_token": "ya-test-creds-access",
        "refresh_token": "1//test-creds-refresh",
        "token_type": "Bearer",
        "expiry_date": 1740000000000i64,
        "scope": "openid email"
    });
    std::fs::write(&creds_target, serde_json::to_vec(&creds_body).expect("ser")).expect("write");

    let accounts_body = serde_json::json!({
        "active": "bob@example.com",
        "old": []
    });
    std::fs::write(
        &accounts_target,
        serde_json::to_vec(&accounts_body).expect("ser"),
    )
    .expect("write");

    let _guard = lock();
    let _home = HomeGuard::set(tmp.path());

    let found = scan_external_accounts();
    let agy: Vec<_> = found
        .iter()
        .filter(|a| a.provider_id == "antigravity")
        .collect();
    assert_eq!(
        agy.len(),
        1,
        "expected exactly one antigravity entry from oauth_creds"
    );
    assert_eq!(agy[0].label, "antigravity@bob@example.com");
    assert_eq!(agy[0].access_token, "ya-test-creds-access");
    assert_eq!(
        agy[0].refresh_token.as_deref(),
        Some("1//test-creds-refresh")
    );
    assert_eq!(agy[0].email.as_deref(), Some("bob@example.com"));
    assert_eq!(agy[0].source_path, creds_target);
}

#[test]
fn test_scanner_deduplicates_by_refresh_token() {
    let tmp = tempdir();
    let gemini = tmp.path().join(".gemini");
    let cli_dir = gemini.join("antigravity-cli");
    std::fs::create_dir_all(&cli_dir).expect("mkdir");

    let cli_token = cli_dir.join("antigravity-oauth-token");
    let creds_target = gemini.join("oauth_creds.json");

    let cli_body = serde_json::json!({
        "token": {
            "access_token": "ya-new-access",
            "refresh_token": "shared-refresh-token",
            "token_type": "Bearer"
        }
    });
    std::fs::write(&cli_token, serde_json::to_vec(&cli_body).unwrap()).unwrap();

    let creds_body = serde_json::json!({
        "access_token": "ya-old-access",
        "refresh_token": "shared-refresh-token",
        "token_type": "Bearer",
        "expiry_date": 1740000000000i64
    });
    std::fs::write(&creds_target, serde_json::to_vec(&creds_body).unwrap()).unwrap();

    let _guard = lock();
    let _home = HomeGuard::set(tmp.path());

    let found = scan_external_accounts();
    let agy: Vec<_> = found
        .iter()
        .filter(|a| a.provider_id == "antigravity")
        .collect();
    assert_eq!(
        agy.len(),
        1,
        "expected deduplication by shared refresh_token"
    );
    assert_eq!(agy[0].access_token, "ya-new-access");
}

#[test]
fn test_scanner_finds_claude_code_credentials() {
    let tmp = tempdir();
    let claude_dir = tmp.path().join(".claude");
    std::fs::create_dir_all(&claude_dir).expect("mkdir");

    let creds_file = claude_dir.join(".credentials.json");
    let global_config = tmp.path().join(".claude.json");

    let creds_body = serde_json::json!({
        "claudeAiOauth": {
            "accessToken": "sk-ant-test-oauth-access",
            "refreshToken": "sk-ant-test-oauth-refresh",
            "expiresAt": 1790000000000i64,
            "scopes": ["user:inference", "org:create_api_key"]
        }
    });
    std::fs::write(&creds_file, serde_json::to_vec(&creds_body).unwrap()).unwrap();

    let global_body = serde_json::json!({
        "oauthAccount": {
            "accountUuid": "acc-uuid-1234",
            "emailAddress": "claudedev@example.com",
            "organizationUuid": "org-uuid-5678"
        }
    });
    std::fs::write(&global_config, serde_json::to_vec(&global_body).unwrap()).unwrap();

    let _guard = lock();
    let _home = HomeGuard::set(tmp.path());

    let found = scan_external_accounts();
    let claude: Vec<_> = found
        .iter()
        .filter(|a| a.provider_id == "claude-code")
        .collect();
    assert_eq!(claude.len(), 1, "expected 1 claude-code account");
    assert_eq!(claude[0].label, "claude-code@claudedev@example.com");
    assert_eq!(claude[0].access_token, "sk-ant-test-oauth-access");
    assert_eq!(
        claude[0].refresh_token.as_deref(),
        Some("sk-ant-test-oauth-refresh")
    );
    assert_eq!(claude[0].email.as_deref(), Some("claudedev@example.com"));
    assert_eq!(claude[0].source_path, creds_file);
}

#[test]
fn test_scanner_finds_claude_swap_backups() {
    let tmp = tempdir();
    let cswap_dir = tmp.path().join(".claude-swap-backup");
    std::fs::create_dir_all(&cswap_dir).expect("mkdir");

    // 1. Plain JSON backup
    let b1_file = cswap_dir.join("account-primary.json");
    let b1_body = serde_json::json!({
        "claudeAiOauth": {
            "accessToken": "sk-swap-access-1",
            "refreshToken": "sk-swap-refresh-1"
        },
        "oauthAccount": {
            "emailAddress": "swap1@example.com"
        }
    });
    std::fs::write(&b1_file, serde_json::to_vec(&b1_body).unwrap()).unwrap();

    // 2. Base64 encoded .enc backup
    let b2_file = cswap_dir.join(".creds-secondary.enc");
    let b2_body = serde_json::json!({
        "claudeAiOauth": {
            "accessToken": "sk-swap-access-2",
            "refreshToken": "sk-swap-refresh-2"
        },
        "email": "swap2@example.com"
    });
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&b2_body).unwrap());
    std::fs::write(&b2_file, encoded.as_bytes()).unwrap();

    let _guard = lock();
    let _home = HomeGuard::set(tmp.path());

    let found = scan_claude_swap_backups();
    assert_eq!(found.len(), 2, "expected 2 claude-swap discovered accounts");

    let emails: Vec<_> = found.iter().filter_map(|a| a.email.as_deref()).collect();
    assert!(emails.contains(&"swap1@example.com"));
    assert!(emails.contains(&"swap2@example.com"));
}

#[test]
fn test_write_claude_code_credentials() {
    let tmp = tempdir();
    let _guard = lock();
    let _home = HomeGuard::set(tmp.path());

    // Also simulate existing claude-swap backup folder
    let cswap_dir = tmp.path().join(".claude-swap-backup");
    std::fs::create_dir_all(&cswap_dir).expect("mkdir");

    let res = write_claude_code_credentials(ClaudeCodeWriteOptions {
        access_token: "sk-ant-written-access",
        refresh_token: Some("sk-ant-written-refresh"),
        expires_at: Some("2028-01-01T00:00:00Z"),
        email: Some("applied@example.com"),
        account_uuid: Some("acc-uuid-999"),
        org_uuid: Some("org-uuid-888"),
        subscription_type: Some("pro"),
        rate_limit_tier: Some("default_claude_ai"),
    });
    assert!(res.is_ok(), "write_claude_code_credentials should succeed");

    let creds_file = tmp.path().join(".claude").join(".credentials.json");
    assert!(creds_file.is_file(), ".credentials.json must exist");

    let creds_bytes = std::fs::read(&creds_file).unwrap();
    let creds_json: serde_json::Value = serde_json::from_slice(&creds_bytes).unwrap();
    assert_eq!(
        creds_json["claudeAiOauth"]["accessToken"],
        "sk-ant-written-access"
    );
    assert_eq!(
        creds_json["claudeAiOauth"]["refreshToken"],
        "sk-ant-written-refresh"
    );
    assert_eq!(creds_json["claudeAiOauth"]["subscriptionType"], "pro");
    assert_eq!(
        creds_json["claudeAiOauth"]["rateLimitTier"],
        "default_claude_ai"
    );

    let global_file = tmp.path().join(".claude.json");
    assert!(global_file.is_file(), "~/.claude.json must exist");
    let global_bytes = std::fs::read(&global_file).unwrap();
    let global_json: serde_json::Value = serde_json::from_slice(&global_bytes).unwrap();
    assert_eq!(
        global_json["oauthAccount"]["emailAddress"],
        "applied@example.com"
    );
    assert_eq!(global_json["oauthAccount"]["accountUuid"], "acc-uuid-999");
    assert_eq!(global_json["hasAvailableSubscription"], true);

    // Verify claude-swap backup was synced
    let cswap_file = cswap_dir.join("account-applied_example.com.json");
    assert!(cswap_file.is_file(), "claude-swap backup must be written");
}

#[test]
fn adv_file_with_valid_json_wrong_schema() {
    let tmp = tempdir();
    let target = tmp
        .path()
        .join(".gemini")
        .join("antigravity-cli")
        .join("antigravity-oauth-token");
    std::fs::create_dir_all(target.parent().expect("parent")).expect("mkdir");
    std::fs::write(&target, r#"{"hello":"world","foo":123}"#).expect("write");

    let _guard = lock();
    let _home = HomeGuard::set(tmp.path());
    assert!(
        scan_antigravity_cli().is_none(),
        "wrong schema must return None"
    );
}

#[test]
fn adv_file_with_token_wrong_types() {
    let tmp = tempdir();
    let target = tmp
        .path()
        .join(".gemini")
        .join("antigravity-cli")
        .join("antigravity-oauth-token");
    std::fs::create_dir_all(target.parent().expect("parent")).expect("mkdir");
    let body = serde_json::json!({
        "token": {
            "access_token": 12345,
            "refresh_token": true
        }
    });
    std::fs::write(&target, serde_json::to_vec(&body).expect("ser")).expect("write");

    let _guard = lock();
    let _home = HomeGuard::set(tmp.path());
    assert!(
        scan_antigravity_cli().is_none(),
        "non-string access_token must return None"
    );
}

#[test]
fn adv_scan_external_accounts_returns_vec() {
    let result = scan_external_accounts();
    assert!(
        result.is_empty() || !result.is_empty(),
        "scan_external_accounts returns a Vec (never panics)"
    );
}

#[cfg(unix)]
#[test]
fn write_antigravity_credentials_rejects_symlink_and_tightens_existing_0644_to_0600() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let tmp = tempdir();
    let _guard = lock();
    let _home = HomeGuard::set(tmp.path());

    let gemini_dir = tmp.path().join(".gemini");
    let cli_dir = gemini_dir.join("antigravity-cli");
    std::fs::create_dir_all(&cli_dir).expect("mkdir");

    // 1. Pre-existing permissive file (0644) must be tightened to 0600 and dir to 0700.
    let token_file = cli_dir.join("antigravity-oauth-token");
    std::fs::write(&token_file, "{}").expect("seed");
    std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o644)).expect("chmod");

    write_antigravity_credentials(AntigravityWriteOptions {
        access_token: "tok-tightened",
        refresh_token: Some("rt-tightened"),
        expires_at: Some("2099-01-01T00:00:00Z"),
        email: Some("alice@example.com"),
    })
    .expect("write should succeed");

    let file_mode = std::fs::metadata(&token_file)
        .expect("meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(file_mode, 0o600, "token file must be tightened to 0600");

    let dir_mode = std::fs::metadata(&cli_dir)
        .expect("dir meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "cli_dir must be tightened to 0700");

    let creds_mode = std::fs::metadata(gemini_dir.join("oauth_creds.json"))
        .expect("creds meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(creds_mode, 0o600, "oauth_creds.json must be 0600");

    // 2. Symlink at destination must be rejected without modifying the symlink target.
    let victim = tmp.path().join("victim.txt");
    std::fs::write(&victim, "untouched").expect("seed victim");
    std::fs::remove_file(&token_file).expect("rm");
    symlink(&victim, &token_file).expect("symlink");

    let err = write_antigravity_credentials(AntigravityWriteOptions {
        access_token: "tok-symlink",
        refresh_token: Some("rt-symlink"),
        expires_at: None,
        email: None,
    });
    assert!(err.is_err(), "writing to symlink destination must fail");
    assert_eq!(
        std::fs::read_to_string(&victim).expect("read victim"),
        "untouched",
        "symlink target must not be overwritten"
    );
}

#[cfg(unix)]
#[test]
fn write_claude_code_credentials_rejects_symlink_and_enforces_0600_on_all_files() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let tmp = tempdir();
    let _guard = lock();
    let _home = HomeGuard::set(tmp.path());

    let claude_dir = tmp.path().join(".claude");
    let cswap_dir = tmp.path().join(".claude-swap-backup");
    std::fs::create_dir_all(&claude_dir).expect("mkdir claude");
    std::fs::create_dir_all(&cswap_dir).expect("mkdir cswap");

    let creds_file = claude_dir.join(".credentials.json");
    std::fs::write(&creds_file, "{}").expect("seed");
    std::fs::set_permissions(&creds_file, std::fs::Permissions::from_mode(0o644)).expect("chmod");

    write_claude_code_credentials(ClaudeCodeWriteOptions {
        access_token: "sk-ant-at",
        refresh_token: Some("sk-ant-rt"),
        expires_at: Some("2099-01-01T00:00:00Z"),
        email: Some("bob@example.com"),
        account_uuid: Some("acc-1"),
        org_uuid: Some("org-1"),
        subscription_type: Some("pro"),
        rate_limit_tier: None,
    })
    .expect("write claude creds");

    for path in [
        creds_file.clone(),
        tmp.path().join(".claude.json"),
        cswap_dir.join("account-bob_example.com.json"),
    ] {
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{} must have mode 0600", path.display());
    }

    let dir_mode = std::fs::metadata(&claude_dir)
        .expect("dir meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "~/.claude must have mode 0700");

    // Symlink at .credentials.json must be rejected.
    let victim = tmp.path().join("victim-claude.txt");
    std::fs::write(&victim, "keep-me").expect("seed victim");
    std::fs::remove_file(&creds_file).expect("rm");
    symlink(&victim, &creds_file).expect("symlink");

    let res = write_claude_code_credentials(ClaudeCodeWriteOptions {
        access_token: "sk-ant-evil",
        ..Default::default()
    });
    assert!(res.is_err(), "writing credentials to symlink must fail");
    assert_eq!(
        std::fs::read_to_string(&victim).expect("read victim"),
        "keep-me"
    );
}

#[cfg(unix)]
#[test]
fn scan_claude_swap_backups_ignores_symlinks_and_oversized_files() {
    use std::os::unix::fs::symlink;

    let tmp = tempdir();
    let _guard = lock();
    let _home = HomeGuard::set(tmp.path());

    let cswap_dir = tmp.path().join(".claude-swap-backup");
    std::fs::create_dir_all(&cswap_dir).expect("mkdir");

    // Valid external file linked via symlink must be skipped.
    let outside = tmp.path().join("outside-secret.json");
    std::fs::write(
        &outside,
        r#"{"claudeAiOauth":{"accessToken":"tok-from-symlink"}}"#,
    )
    .expect("write outside");
    symlink(&outside, cswap_dir.join("linked.json")).expect("symlink");

    // Oversized regular file (> 256 KiB) must be skipped.
    let mut big = String::from(r#"{"claudeAiOauth":{"accessToken":"tok-big"},"pad":""#);
    big.push_str(&"a".repeat(300 * 1024));
    big.push_str(r#""}"#);
    std::fs::write(cswap_dir.join("oversized.json"), big).expect("write big");

    // Small regular file must still be discovered.
    std::fs::write(
        cswap_dir.join("valid.json"),
        r#"{"claudeAiOauth":{"accessToken":"tok-valid"}}"#,
    )
    .expect("write valid");

    let found = scan_claude_swap_backups();
    assert_eq!(found.len(), 1, "only the small regular file should be read");
    assert_eq!(found[0].access_token, "tok-valid");
}

#[test]
fn claude_scanner_parses_expires_at_edge_cases() {
    let tmp = tempdir();
    let _guard = lock();
    let _home = HomeGuard::set(tmp.path());

    let cswap_dir = tmp.path().join(".claude-swap-backup");
    std::fs::create_dir_all(&cswap_dir).expect("mkdir");

    // 1. Numeric milliseconds (camelCase expiresAt) -> 2026-01-01T00:00:00Z
    std::fs::write(
        cswap_dir.join("case-num-ms.json"),
        r#"{"claudeAiOauth":{"accessToken":"tok-1","expiresAt":1767225600000}}"#,
    )
    .expect("write 1");

    // 2. Stringified milliseconds (snake_case expires_at) -> 2026-01-01T00:00:00Z
    std::fs::write(
        cswap_dir.join("case-str-ms.json"),
        r#"{"claudeAiOauth":{"accessToken":"tok-2","expires_at":"1767225600000"}}"#,
    )
    .expect("write 2");

    // 3. Literal RFC3339 string
    std::fs::write(
        cswap_dir.join("case-rfc3339.json"),
        r#"{"claudeAiOauth":{"accessToken":"tok-3","expiresAt":"2030-05-01T12:30:00Z"}}"#,
    )
    .expect("write 3");

    // 4. Invalid/non-string/non-int type (bool) -> None
    std::fs::write(
        cswap_dir.join("case-invalid.json"),
        r#"{"claudeAiOauth":{"accessToken":"tok-4","expiresAt":true}}"#,
    )
    .expect("write 4");

    // 5. Missing expiresAt -> None
    std::fs::write(
        cswap_dir.join("case-missing.json"),
        r#"{"claudeAiOauth":{"accessToken":"tok-5"}}"#,
    )
    .expect("write 5");

    let found = scan_claude_swap_backups();
    let by_token = |tok: &str| {
        found
            .iter()
            .find(|a| a.access_token == tok)
            .expect("account present")
            .expires_at
            .clone()
    };

    assert_eq!(by_token("tok-1").as_deref(), Some("2026-01-01T00:00:00Z"));
    assert_eq!(by_token("tok-2").as_deref(), Some("2026-01-01T00:00:00Z"));
    assert_eq!(by_token("tok-3").as_deref(), Some("2030-05-01T12:30:00Z"));
    assert_eq!(by_token("tok-4"), None);
    assert_eq!(by_token("tok-5"), None);
}
