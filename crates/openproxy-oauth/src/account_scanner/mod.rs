//! External CLI credential scanner & manager.
//!
//! Discovers OAuth credentials from host tools (Antigravity CLI, Claude Code CLI,
//! Claude-Swap backups) and synchronizes credentials back to the local environment.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub(crate) mod antigravity;
pub(crate) mod claude_code;

pub(crate) mod local_sync;

#[cfg(test)]
#[path = "../../tests/unit/account_scanner__tests.rs"]
mod tests;

pub use antigravity::{
    AntigravityWriteOptions, scan_antigravity_cli, scan_antigravity_oauth_creds,
    write_antigravity_credentials,
};
pub use claude_code::{
    ClaudeCodeWriteOptions, claude_config_dir, scan_claude_code_cli, scan_claude_swap_backups,
    write_claude_code_credentials,
};
pub use local_sync::{
    antigravity_account_matches, check_local_cli_updated_tokens, claude_code_account_matches,
    sync_to_local_cli_if_active, write_account_to_claude_code_cli,
};

/// Home directory via `std::env::var_os("HOME")`, fallback to `USERPROFILE`.
pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredAccount {
    /// Provider ID: `"antigravity"`, `"claude-code"`, etc.
    pub provider_id: String,
    /// Suggested label, e.g. `"antigravity-cli@alice@example.com"` or `"claude-code@user@example.com"`.
    pub label: String,
    /// Raw OAuth access token (encrypted in DB upon import).
    pub access_token: String,
    /// OAuth refresh token, needed for background refresh.
    pub refresh_token: Option<String>,
    /// User email if available.
    pub email: Option<String>,
    /// Source file path (for audit / duplicate skipping).
    pub source_path: PathBuf,
    /// Provider-specific metadata (e.g. account_uuid, organization_uuid).
    pub oauth_provider_specific: Option<String>,
    /// Token expiry timestamp in RFC 3339 format if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

impl DiscoveredAccount {
    /// Security (OP-18): a metadata-only copy for dry-run / preview responses.
    pub fn redacted(&self) -> Self {
        Self {
            provider_id: self.provider_id.clone(),
            label: self.label.clone(),
            access_token: "***redacted***".to_string(),
            refresh_token: self
                .refresh_token
                .as_ref()
                .map(|_| "***redacted***".to_string()),
            email: self.email.clone(),
            source_path: self.source_path.clone(),
            oauth_provider_specific: self.oauth_provider_specific.clone(),
            expires_at: self.expires_at.clone(),
        }
    }
}

fn push_if_unique(accounts: &mut Vec<DiscoveredAccount>, candidate: DiscoveredAccount) {
    let duplicate = accounts.iter().any(|a| {
        a.provider_id == candidate.provider_id
            && ((a.email.is_some() && a.email == candidate.email)
                || a.access_token == candidate.access_token
                || (a.refresh_token.is_some() && a.refresh_token == candidate.refresh_token))
    });
    if !duplicate {
        accounts.push(candidate);
    }
}

/// Discovers accounts from local CLIs (Antigravity CLI, Antigravity OAuth creds,
/// Claude Code CLI, Claude-Swap backups).
pub fn scan_external_accounts() -> Vec<DiscoveredAccount> {
    let mut accounts = Vec::new();
    for candidate in [
        scan_antigravity_cli(),
        scan_antigravity_oauth_creds(),
        scan_claude_code_cli(),
    ]
    .into_iter()
    .flatten()
    {
        push_if_unique(&mut accounts, candidate);
    }
    for cswap_acc in scan_claude_swap_backups() {
        push_if_unique(&mut accounts, cswap_acc);
    }
    accounts
}

/// Maximum bytes read from a single CLI credential or backup file (256 KiB).
pub(crate) const MAX_CRED_FILE_BYTES: u64 = 256 * 1024;

#[cfg(unix)]
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "x86", target_arch = "riscv64")
))]
pub(crate) const O_NOFOLLOW: i32 = 0o400000;

#[cfg(unix)]
#[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
pub(crate) const O_NOFOLLOW: i32 = 0o100000;

#[cfg(unix)]
#[cfg(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
))]
pub(crate) const O_NOFOLLOW: i32 = 0x0100;

#[cfg(unix)]
#[cfg(not(any(
    all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "aarch64",
            target_arch = "arm"
        )
    ),
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
)))]
pub(crate) const O_NOFOLLOW: i32 = 0;

/// Creates `dir` (and any missing parents) with mode `0700` on Unix.
pub(crate) fn create_dir_all_0700(dir: &std::path::Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::symlink_metadata(dir)
            && meta.file_type().is_dir()
        {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// Atomically writes sensitive credential data to `path` with mode `0600` on Unix,
/// refusing to follow or overwrite symlinks.
pub(crate) fn write_secret_file_0600(
    path: &std::path::Path,
    contents: &[u8],
) -> Result<(), crate::error::CoreError> {
    use std::io::Write;

    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(crate::error::CoreError::Validation(format!(
            "Refusing to write credentials to symlink: {}",
            path.display()
        )));
    }

    let parent = path.parent().ok_or_else(|| {
        crate::error::CoreError::Validation(format!(
            "Cannot determine parent directory for {}",
            path.display()
        ))
    })?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("credentials");

    let nonce: u64 = rand::random();
    let tmp_path = parent.join(format!(
        ".{file_name}.tmp-{}-{nonce:016x}",
        std::process::id()
    ));

    let mut open_opts = std::fs::OpenOptions::new();
    open_opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.mode(0o600);
        if O_NOFOLLOW != 0 {
            open_opts.custom_flags(O_NOFOLLOW);
        }
    }

    let mut file = open_opts.open(&tmp_path).map_err(|e| {
        crate::error::CoreError::Validation(format!(
            "Failed to create temporary credential file {}: {e}",
            tmp_path.display()
        ))
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = file.set_permissions(std::fs::Permissions::from_mode(0o600)) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(crate::error::CoreError::Validation(format!(
                "Failed to set 0600 permissions on {}: {e}",
                tmp_path.display()
            )));
        }
    }

    if let Err(e) = file.write_all(contents).and_then(|()| file.flush()) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(crate::error::CoreError::Validation(format!(
            "Failed to write to {}: {e}",
            path.display()
        )));
    }
    drop(file);

    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(crate::error::CoreError::Validation(format!(
            "Refusing to overwrite symlink: {}",
            path.display()
        )));
    }

    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(crate::error::CoreError::Validation(format!(
            "Failed to atomically replace {}: {e}",
            path.display()
        )));
    }

    Ok(())
}

/// Reads a regular (non-symlink) file up to `max_bytes`, failing if the path is a
/// symlink, special file, or exceeds `max_bytes`.
pub(crate) fn read_regular_file_bounded(
    path: &std::path::Path,
    max_bytes: u64,
) -> std::io::Result<Vec<u8>> {
    use std::io::Read;

    let meta = std::fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path is not a regular file",
        ));
    }

    let mut open_opts = std::fs::OpenOptions::new();
    open_opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if O_NOFOLLOW != 0 {
            open_opts.custom_flags(O_NOFOLLOW);
        }
    }

    let file = open_opts.open(path)?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if (buf.len() as u64) > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds maximum allowed size",
        ));
    }
    Ok(buf)
}

/// Reads and parses a bounded regular JSON file (refusing symlinks via
/// [`read_regular_file_bounded`]). Returns `None` on `NotFound`, or logs a
/// warning and returns `None` on I/O or JSON parse errors.
pub(crate) fn read_json_file_bounded(
    path: &std::path::Path,
    max_bytes: u64,
    context: &str,
) -> Option<serde_json::Value> {
    let bytes = match read_regular_file_bounded(path, max_bytes) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "account_scanner: cannot read {context}"
            );
            return None;
        }
    };
    match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "account_scanner: {context} JSON parse failed"
            );
            None
        }
    }
}

/// Parse an optional RFC 3339 expiry string to Unix epoch milliseconds,
/// falling back to `now + 1h` when absent or unparseable.
pub(crate) fn rfc3339_to_expiry_ms_or_default(expires_at: Option<&str>) -> i64 {
    expires_at
        .and_then(|exp| chrono::DateTime::parse_from_rfc3339(exp).ok())
        .map_or_else(
            || (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp_millis(),
            |dt| dt.timestamp_millis(),
        )
}
