use super::*;

use std::path::PathBuf;

fn fresh_conn() -> (Connection, PathBuf) {
    let conn = openproxy_db::testing::open_in_memory();
    (conn, PathBuf::from(":memory:"))
}

#[test]
fn bootstrap_writes_plaintext_to_root_only_file_next_to_db() {
    let dir = openproxy_db::testing::TempDir::new("openproxy-bootstrap").expect("tmp");
    let db_path = dir.path().join("data.db");
    let mut conn = Connection::open(&db_path).expect("open db");
    openproxy_db::migrations::run(&mut conn).expect("migrations");

    let r = ensure_bootstrap_key(&conn, "bootstrap")
        .expect("bootstrap")
        .expect("created");

    let file = dir.path().join(BOOTSTRAP_KEY_FILENAME);
    let contents = std::fs::read_to_string(&file).expect("drop file exists");
    assert!(contents.lines().any(|l| l == r.plaintext), "{contents}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "drop file must be owner-only");
    }
}

#[test]
fn bootstrap_creates_first_key() {
    let (conn, _p) = fresh_conn();
    let result = ensure_bootstrap_key(&conn, "bootstrap").expect("bootstrap");
    let r = result.expect("non-empty result on empty table");
    assert!(r.plaintext.starts_with("op_live_"));
    // manage + chat so one key reaches both endpoint families.
    let key = api_keys::get_by_id(&conn, r.id)
        .expect("get")
        .expect("present");
    assert!(key.scopes.contains(&"manage".to_string()));
    assert!(key.scopes.contains(&"chat".to_string()));
}

#[test]
fn bootstrap_is_noop_when_keys_exist() {
    let (conn, _p) = fresh_conn();
    let (_existing, _) = api_keys::create(
        &conn,
        CreateApiKeyInput {
            label: Some("pre".into()),
            scopes: vec!["chat".into()],
            ..Default::default()
        },
        "admin",
    )
    .expect("seed");

    let r = ensure_bootstrap_key(&conn, "bootstrap").expect("bootstrap");
    assert!(r.is_none(), "no-op on populated table");
}

#[test]
fn test_parse_bool_env() {
    assert!(parse_bool_env("1"));
    assert!(parse_bool_env("true"));
    assert!(parse_bool_env("TRUE"));
    assert!(parse_bool_env("True"));
    assert!(parse_bool_env("yes"));
    assert!(parse_bool_env("YES"));
    assert!(parse_bool_env("on"));
    assert!(parse_bool_env("ON"));
    assert!(parse_bool_env("  true  "));

    assert!(!parse_bool_env("0"));
    assert!(!parse_bool_env("false"));
    assert!(!parse_bool_env("no"));
    assert!(!parse_bool_env("off"));
    assert!(!parse_bool_env(""));
    assert!(!parse_bool_env("random_string"));
}

#[test]
fn test_bootstrap_log_flag_default() {
    // By default, if the env var is not set, logging is disabled
    if std::env::var_os(LOG_BOOTSTRAP_KEY_ENV).is_none() {
        assert!(!is_bootstrap_key_log_enabled());
    }
}
