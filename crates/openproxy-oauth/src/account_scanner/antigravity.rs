//! Antigravity CLI and OAuth credentials scanner.

use super::{DiscoveredAccount, home_dir};

/// `Some` si el token file del agy-cli existe, se parsea y trae `access_token`.
/// Cualquier fallo (ausente, permisos, JSON inválido, sin access_token) → `None` con un `warn`
/// log; el caller decide.
fn build_antigravity_account(
    access_token: String,
    refresh_token: Option<String>,
    email: Option<String>,
    label_prefix: &str,
    fallback_label: &str,
    source_path: std::path::PathBuf,
    expires_at: Option<String>,
) -> DiscoveredAccount {
    let label = match email.as_deref() {
        Some(e) => format!("{label_prefix}@{e}"),
        None => fallback_label.to_string(),
    };
    DiscoveredAccount {
        provider_id: "antigravity".to_string(),
        label,
        access_token,
        refresh_token,
        email,
        source_path,
        oauth_provider_specific: None,
        expires_at,
    }
}

pub fn scan_antigravity_cli() -> Option<DiscoveredAccount> {
    let path = home_dir()?
        .join(".gemini")
        .join("antigravity-cli")
        .join("antigravity-oauth-token");

    let v = super::read_json_file_bounded(
        &path,
        super::MAX_CRED_FILE_BYTES,
        "antigravity-cli token file",
    )?;

    let Some(access_token) = v
        .get("token")
        .and_then(|t| t.get("access_token"))
        .and_then(|a| a.as_str())
        .map(str::to_string)
    else {
        tracing::warn!(path = %path.display(),
            "account_scanner: antigravity-cli file missing access_token");
        return None;
    };

    let refresh_token = v
        .get("token")
        .and_then(|t| t.get("refresh_token"))
        .and_then(|s| s.as_str())
        .map(str::to_string);

    let expires_at = v
        .get("token")
        .and_then(|t| t.get("expiry"))
        .and_then(|e| e.as_str())
        .map(str::to_string);

    let email = v
        .get("user")
        .and_then(|u| u.get("email"))
        .and_then(|e| e.as_str())
        .map(str::to_string);

    Some(build_antigravity_account(
        access_token,
        refresh_token,
        email,
        "antigravity-cli",
        "antigravity-cli",
        path,
        expires_at,
    ))
}

/// Escanea `~/.gemini/oauth_creds.json`, sincronizado por Antigravity-Manager y la
/// CLI en sesiones SSH/contenedores.
pub fn scan_antigravity_oauth_creds() -> Option<DiscoveredAccount> {
    let home = home_dir()?;
    let path = home.join(".gemini").join("oauth_creds.json");

    let v =
        super::read_json_file_bounded(&path, super::MAX_CRED_FILE_BYTES, "oauth_creds.json file")?;

    let Some(access_token) = v
        .get("access_token")
        .and_then(|a| a.as_str())
        .map(str::to_string)
    else {
        tracing::warn!(path = %path.display(),
            "account_scanner: oauth_creds.json missing access_token");
        return None;
    };

    let refresh_token = v
        .get("refresh_token")
        .and_then(|s| s.as_str())
        .map(str::to_string);

    // email activo de ~/.gemini/google_accounts.json
    let mut email = None;
    let accounts_path = home.join(".gemini").join("google_accounts.json");
    if let Some(acc_v) = super::read_json_file_bounded(
        &accounts_path,
        super::MAX_CRED_FILE_BYTES,
        "google_accounts.json",
    ) {
        email = acc_v
            .get("active")
            .and_then(|e| e.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string);
    }

    // fallback: claims del JWT id_token
    if email.is_none()
        && let Some(id_tok) = v.get("id_token").and_then(|s| s.as_str())
        && let Some(claims) = openproxy_adapters::jwt::payload_json(id_tok)
    {
        email = claims
            .get("email")
            .and_then(|e| e.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string);
    }

    let expires_at = v
        .get("expiry_date")
        .and_then(|e| e.as_i64())
        .and_then(|ms| {
            chrono::DateTime::from_timestamp_millis(ms)
                .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        });

    Some(build_antigravity_account(
        access_token,
        refresh_token,
        email,
        "antigravity",
        "antigravity-oauth",
        path,
        expires_at,
    ))
}

#[derive(Debug, Clone, Default)]
pub struct AntigravityWriteOptions<'a> {
    pub access_token: &'a str,
    pub refresh_token: Option<&'a str>,
    pub expires_at: Option<&'a str>,
    pub email: Option<&'a str>,
}

pub fn write_antigravity_credentials(
    opts: AntigravityWriteOptions<'_>,
) -> Result<std::path::PathBuf, crate::error::CoreError> {
    let home = home_dir().ok_or_else(|| {
        crate::error::CoreError::Validation("Could not determine home directory".into())
    })?;
    let gemini_dir = home.join(".gemini");
    let cli_dir = gemini_dir.join("antigravity-cli");

    super::create_dir_all_0700(&cli_dir).map_err(|e| {
        crate::error::CoreError::Validation(format!(
            "Failed to create ~/.gemini/antigravity-cli: {e}"
        ))
    })?;

    let token_file = cli_dir.join("antigravity-oauth-token");
    let payload = serde_json::json!({
        "token": {
            "access_token": opts.access_token,
            "token_type": "Bearer",
            "refresh_token": opts.refresh_token.unwrap_or_default(),
            "expiry": opts.expires_at.unwrap_or_default(),
        },
        "auth_method": "consumer"
    });
    let payload_str = serde_json::to_string(&payload).map_err(|e| {
        crate::error::CoreError::Validation(format!("Failed to serialize payload: {e}"))
    })?;

    super::write_secret_file_0600(&token_file, payload_str.as_bytes())?;

    // Gemini CLI también lee ~/.gemini/oauth_creds.json (SSH y contenedores).
    let creds_file = gemini_dir.join("oauth_creds.json");
    let expiry_ms = super::rfc3339_to_expiry_ms_or_default(opts.expires_at);
    let creds_payload = serde_json::json!({
        "access_token": opts.access_token,
        "refresh_token": opts.refresh_token.unwrap_or_default(),
        "token_type": "Bearer",
        "expiry_date": expiry_ms,
        "scope": "https://www.googleapis.com/auth/userinfo.email openid https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.profile"
    });
    if let Ok(json_str) = serde_json::to_string_pretty(&creds_payload) {
        let _ = super::write_secret_file_0600(&creds_file, json_str.as_bytes());
    }

    if let Some(em) = opts.email.filter(|s| !s.trim().is_empty()) {
        let accounts_file = gemini_dir.join("google_accounts.json");
        let accounts_payload = serde_json::json!({
            "active": em,
            "old": []
        });
        if let Ok(json_str) = serde_json::to_string_pretty(&accounts_payload) {
            let _ = super::write_secret_file_0600(&accounts_file, json_str.as_bytes());
        }
    }

    Ok(token_file)
}
