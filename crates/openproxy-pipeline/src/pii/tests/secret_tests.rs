use super::super::*;
use openproxy_types::config::PiiEntity;

#[test]
fn test_i18n_label_after_api_key_is_not_a_secret() {
    // Session 20261104_064253_23d6c6: the i18n string
    // `"login.api_key_label": "API Key"` was redacted as a secret value
    // behind the `api_key_label` field name. The agent saw a placeholder in
    // its own history while the file on disk was correct, and had to stop
    // editing values by hand to avoid writing the placeholder into code.
    let engine = PiiEngine::new(&[PiiEntity::Secret]);
    let mut session = PiiSession::new(true);
    let payload = "  \"login.api_key_label\": \"API Key\",\n  \"login.submit\": \"Login\",\n  \"login.placeholder\": \"Enter your manage-scope API key\",\n";
    let red = engine.redact_text(payload, &mut session);
    assert!(!red.contains("sec_"), "redacted: {red}");
    assert_eq!(session.restore_text(&red), payload);
}

#[test]
fn test_module_path_with_key_word_is_not_a_secret() {
    // Session 20261110_224747_dd8331: a rustc error mentioning
    // `openproxy_core::api_keys::CreateApiKeyInput` had the type path
    // `:CreateApiKeyInput` redacted as a secret value behind the `api_keys`
    // module name. The agent saw its own broken input and the compile error
    // became undecipherable.
    let engine = PiiEngine::new(&[PiiEntity::Secret]);
    let mut session = PiiSession::new(true);
    let payload = "  --> crates/openproxy-server/src/handlers/admin/model_tester/mod.rs:51:41\n   |\n51 |                 openproxy_core::api_keys::CreateApiKeyInput {\n   |                                         ^\nhelp: use a double colon instead\n";
    let red = engine.redact_text(payload, &mut session);
    assert!(!red.contains("sec_"), "redacted: {red}");
    assert!(red.contains("api_keys::CreateApiKeyInput"));
    assert_eq!(session.restore_text(&red), payload);
}

#[test]
fn test_secrets_and_api_keys_redaction() {
    let engine = PiiEngine::new(&[PiiEntity::Secret]);
    let mut session = PiiSession::new(true);
    let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
    let input = format!(
        "Keys: Bearer secret_bearer_token_1234567890, OpenAI sk-proj-1234567890abcdefghijklmn, AWS AKIAIOSFODNN7EXAMPLE, GitHub ghp_123456789012345678901234567890123456, JWT: {jwt}."
    );
    let redacted = engine.redact_text(&input, &mut session);
    assert!(
        redacted.contains("Bearer sec_")
            && redacted.contains("sk-proj-")
            && redacted.contains("ghp_")
    );
    for leaked in [
        "secret_bearer_token_1234567890",
        "sk-proj-1234567890abcdefghijklmn",
        "AKIAIOSFODNN7EXAMPLE",
        "ghp_123456789012345678901234567890123456",
        jwt,
    ] {
        assert!(!redacted.contains(leaked), "leaked: {leaked}");
    }
    assert_eq!(session.restore_text(&redacted), input);
}

#[test]
fn test_base64_secrets_and_google_api_keys() {
    let engine = PiiEngine::new(&[PiiEntity::Secret]);
    let mut session = PiiSession::new(true);
    let (gk, bb64, lb64) = (
        "AIzaSyDaP5x9qY7z1W3e5R7t9Y1u3I5o7P9a1S3",
        "Bearer abcd+efgh/ijkl=1234567890123456",
        "api_key: \"secret+key/with=special/chars1234567\"",
    );
    let text = format!("Credentials: Google {gk}, {bb64}, {lb64}.");
    let red = engine.redact_text(&text, &mut session);
    assert!(
        !red.contains(gk)
            && !red.contains("abcd+efgh/ijkl=1234567890123456")
            && !red.contains("secret+key/with=special/chars1234567")
    );
    assert_eq!(session.restore_text(&red), text);
}

#[test]
fn test_cascading_substitution_prevention() {
    let mut session = PiiSession::new(true);
    let k1 = session.get_or_create_placeholder(PiiEntity::Secret, "<EMAIL_1>");
    let e1 = session.get_or_create_placeholder(PiiEntity::Email, "alice@example.com");
    let text = format!("Key is {k1} and email is {e1}.");
    assert_eq!(
        session.restore_text(&text),
        "Key is <EMAIL_1> and email is alice@example.com."
    );
}

#[test]
fn test_base64_bearer_with_padding_redaction() {
    let engine = PiiEngine::new(&[PiiEntity::Secret]);
    let mut session = PiiSession::new(true);
    let text = "Auth: Bearer c29tZXRva2VuZXhhbXBsZTEyMw== in header.";
    let red = engine.redact_text(text, &mut session);
    assert!(!red.contains("c29tZXRva2VuZXhhbXBsZTEyMw==") && !red.contains("=="));
    assert_eq!(session.restore_text(&red), text);
}

#[test]
fn test_cloudflare_credentials_redaction() {
    let engine = PiiEngine::new(&PiiEntity::ALL);
    let mut session = PiiSession::new(true);
    let input = "ID de cuenta\ne1f8a9b2c3d4e5f67890abcdef123456\nTu token de API\ncfat_1A2B3C4D5E6F7a8b9c0d1e2f3a4b5c6d7e8f9a0b\nID de clave de acceso\na1b2c3d4e5f67890abcdef1234567890\nClave de acceso secreta\n0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";
    let red = engine.redact_text(input, &mut session);
    assert_eq!(session.restore_text(&red), input);
}

#[test]
fn test_env_vars_and_service_credentials() {
    let engine = PiiEngine::new(&PiiEntity::ALL);
    let cases = [
        ("CF_Token=lSy1234567890abcdef1234567890abcdef12", true),
        (
            "SEARXNG_SECRET=000111222333444555666777888999aaabbbcccdddeeefff0001112223334445",
            true,
        ),
        ("SECRET=1i8s9dt1y98234710928374109283741", true),
        ("WORDPRESS_DB_PASSWORD=act_secure_password_here_12345", true),
        ("GATECHA_ADMIN_PASSWORD=u4Tsuperadminpass123", true),
        (
            "TELEGRAM_BOT_TOKEN=7281928374:Agk12345678901234567890123456789012",
            true,
        ),
        (
            "INSTATIC_SECRET_KEY=a1z9uwsupersecretkeybase64padding==",
            true,
        ),
        ("MYSQL_ROOT_PASSWORD=my_super_root_pass_123", true),
        ("N8N_BASIC_AUTH_USER=admin", false),
        ("PORT=8080", false),
        ("DEBUG=true", false),
    ];
    for (input, should_redact) in cases {
        let mut session = PiiSession::new(true);
        let red = engine.redact_text(input, &mut session);
        if should_redact {
            assert!(!session.is_empty(), "Expected redact: {input}");
            assert_eq!(session.restore_text(&red), input);
        } else {
            assert!(session.is_empty(), "Expected no redact: {input}");
            assert_eq!(red, input);
        }
    }
}

#[test]
fn test_connection_strings_and_new_platform_secrets() {
    let engine = PiiEngine::new(&PiiEntity::ALL);
    let check = |input: &str, must_hide: &[&str]| {
        let mut session = PiiSession::new(true);
        let red = engine.redact_text(input, &mut session);
        for h in must_hide {
            assert!(!red.contains(h), "Found {h} in {red}");
        }
        assert_eq!(session.restore_text(&red), input);
    };
    check(
        "Connect postgres://usuario:MI_PASSWORD_SECRETO@db.internal:5432/app",
        &["MI_PASSWORD_SECRETO"],
    );
    check(
        "Authorization: Basic dXNlcjpwYXNzd29yZDEyMzQ1Njc4",
        &["dXNlcjpwYXNzd29yZDEyMzQ1Njc4"],
    );
    let (sk_or, sk_live) = (
        format!("sk-or-v1-{}", "a1b2".repeat(16)),
        format!("sk_live_{}", "c9d0".repeat(6)),
    );
    check(
        &format!("Tokens: {sk_or} and {sk_live}"),
        &[&sk_or, &sk_live],
    );
    check(
        "Run mysql -u root -p'supersecret123' and curl -u user:apipassword",
        &["supersecret123", "apipassword"],
    );
    check(
        "User IBAN ES9121000418450200051332.",
        &["ES9121000418450200051332"],
    );
    check(
        "-----BEGIN PGP PRIVATE KEY BLOCK-----\nlCoEYWJjZGVmZ2hpams=\n-----END PGP PRIVATE KEY BLOCK-----",
        &["lCoEYWJjZGVmZ2hpams="],
    );
}

#[test]
fn test_production_config_fixtures_redaction() {
    let engine = PiiEngine::new(&PiiEntity::ALL);
    let fixtures = [
        "CLOUDFLARE_API_TOKEN=mock_cf_token_40_chars_abcdef1234567890\nZONE_ID=f185016a2dfa10e924d8fa05e2aedfcd\n",
        "https://media.example.com/serve?token=MockFamilyToken32CharsValue12345\n",
        "MYSQL_ROOT_PASSWORD=MockRootPassword_32CharsRandom01\n",
        "GATECHA_DB_DSN: \"appuser:supersecretpass123@tcp(db:3306)/app\"\n",
        "password: $2a$10$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy\n",
        "SAVED_CF_Token='cfat_mocktoken1234567890abcdef1234567890'\n",
        "-----BEGIN EC PRIVATE KEY-----\nMHcCAQEEIG1vY2tfcHJpdmF0ZV9rZXlfZm9yX3Rlc3Rpbmdfb25seV9ub3RfcmVhbA==\n-----END EC PRIVATE KEY-----\n",
        "ENDPOINT_KEY=op_live_mocklivekey1234567890abcdef1234567890\n",
    ];
    for f in fixtures {
        let mut session = PiiSession::new(true);
        let red = engine.redact_text(f, &mut session);
        assert!(!session.is_empty());
        assert_eq!(session.restore_text(&red), f);
    }
}

#[test]
fn test_seed_existing_placeholders_utf8_char_boundaries() {
    let mut session = PiiSession::new(true);
    let text = "Here is a truncated secret: sk-… and another sk-proj-🚀 and sec_…\n\
                Also IP prefix truncated: 10.240.… and 10.240.árbol\n\
                Also numeric prefix truncated: 89410294… and 89410294🚀\n\
                Email prefix with non-ascii: testñ99@outlook.com and …12@fastmail.com\n\
                Bracketed format: <KEY_…> and <KEY_15> and (P…)\n\
                Persona placeholder with multi-byte: Alex Vance (P3) and Marcus Sterling [P7]";
    session.seed_existing_placeholders(text);
    assert_eq!(*session.counts.get(&PiiEntity::Secret).unwrap_or(&0), 15);
    assert_eq!(*session.counts.get(&PiiEntity::Person).unwrap_or(&0), 7);
    assert_eq!(*session.counts.get(&PiiEntity::Email).unwrap_or(&0), 99);
}

#[test]
fn test_seed_existing_placeholders_exact_sk_ellipsis_panic() {
    let mut session = PiiSession::new(true);
    let padding = "a".repeat(1000);
    session.seed_existing_placeholders(&format!(
        "{padding}sk-…more text sk-proj-… op_live_… 10.240.…"
    ));
}

#[test]
fn test_deterministic_compact_secret_placeholders() {
    let key = "6df92a6a557b4e72898e81d430db23a6";
    let mut s1 = PiiSession::new(true);
    let p1 = s1.get_or_create_placeholder(PiiEntity::Secret, key);
    assert_eq!(p1.len(), 12);
    assert!(p1.starts_with("sec_"));

    let mut s2 = PiiSession::new(true);
    let p2 = s2.get_or_create_placeholder(PiiEntity::Secret, key);
    assert_eq!(p1, p2);
    assert_eq!(
        s1.restore_text(&format!("token: {p1}")),
        format!("token: {key}")
    );

    let proj_key = "sk-proj-1234567890abcdefghijklmn";
    let pp1 = s1.get_or_create_placeholder(PiiEntity::Secret, proj_key);
    assert_eq!(pp1.len(), 16);
    assert!(pp1.starts_with("sk-proj-"));
    assert_eq!(
        pp1,
        s2.get_or_create_placeholder(PiiEntity::Secret, proj_key)
    );
}

/// A credential-shaped value that is a variable bound in the same payload is
/// a reference, not a secret. Redacting it renames the variable and breaks
/// every read of it: in a real session `RT_RAW` became `sec_1f689c8a` inside
/// a Python script, and the agent copied the placeholder into the assignment.
#[test]
fn test_labeled_value_that_is_an_assigned_variable_is_not_a_secret() {
    let engine = PiiEngine::new(&PiiEntity::ALL);
    let mut session = PiiSession::new(true);
    let script = "RT_RAW = sys.stdin.readline().strip()\n\
                  AT_RAW = sys.stdin.readline().strip()\n\
                  RT = RT_RAW[7:].strip() if RT_RAW.lower().startswith(\"bearer \") else RT_RAW\n\
                  VARIANTS = [\n\
                  \x20   (\"A raw+dev\", {\"refresh_token\": RT, \"source_id\": \"autoclaw\"}),\n\
                  \x20   (\"C bearer\", {\"refresh_token\": RT_RAW, \"source_id\": \"autoclaw\"}),\n\
                  ]\n\
                  print(\"rt len raw:\", len(RT), flush=True)\n";
    let red = engine.redact_text(script, &mut session);
    // The variables survive verbatim: the script must still run.
    assert_eq!(red, script);
    assert!(session.is_empty());

    // Control: a literal credential behind the same label is still redacted,
    // and the roundtrip returns the original.
    let mut control = PiiSession::new(true);
    let payload = "RT_RAW = sys.stdin.readline().strip()\n\
                   payload = {\"refresh_token\": \"a1b2c3d4e5f6a7b8\", \"source_id\": \"autoclaw\"}\n";
    let red_control = engine.redact_text(payload, &mut control);
    assert!(red_control.contains("RT_RAW = sys.stdin.readline().strip()"));
    assert!(!red_control.contains("a1b2c3d4e5f6a7b8"));
    assert_eq!(control.restore_text(&red_control), payload);
}

/// The same rule for URL query parameters and CLI flags: `?token={var}` and
/// `-p{var}` read a variable, they do not carry a credential.
#[test]
fn test_variable_reference_in_url_param_and_cli_flag_is_not_a_secret() {
    let engine = PiiEngine::new(&PiiEntity::ALL);
    let mut session = PiiSession::new(true);
    let script = "session_token = fetch_token()\n\
                  url = f\"https://api.example.com/v1?token={session_token}\"\n\
                  deploy = \"cargo run -p\" + openproxy_server\n\
                  openproxy_server = \"openproxy-server\"\n";
    let red = engine.redact_text(script, &mut session);
    assert!(red.contains("?token={session_token}"));
    assert!(red.contains("-p\" + openproxy_server"));
    assert_eq!(session.restore_text(&red), script);
}

/// Shell spellings of the same idea: `$VAR`, `${VAR}` and an `sshpass -p$VAR`
/// read a variable. Masking any of them breaks the command, which is how a
/// real session ended up running `sshpass -psec_86019c-p0`.
#[test]
fn test_shell_variable_spellings_and_sshpass_are_not_secrets() {
    let engine = PiiEngine::new(&PiiEntity::ALL);
    let mut session = PiiSession::new(true);
    let script = concat!(
        "SSH_PASS = os.environ[\"SSH_PASS\"]\n",
        "cmd = \"sshpass -p$SSH_PASS ssh rot@10.0.0.1\"\n",
        "cmd2 = \"sshpass -p${SSH_PASS} ssh rot@10.0.0.1\"\n",
    );
    let red = engine.redact_text(script, &mut session);
    assert!(
        red.contains("-p$SSH_PASS"),
        "shell variable was masked: {red}"
    );
    assert!(
        red.contains("-p${SSH_PASS}"),
        "braced variable was masked: {red}"
    );
    assert!(
        !red.contains("sec_"),
        "a variable was masked as a secret: {red}"
    );
    assert_eq!(session.restore_text(&red), script);
}

/// Real incident (2026-11-08): the CLI flag regex read the
/// `-p` inside `step-5-preview` as a flag and redacted the word `review`,
/// turning every model slug into `step-5-psec_0b3dd3a1`. The agent then
/// wrote that placeholder into its pricing config and the network answered
/// `not_found`. A bare lowercase word behind `-p` is a slug fragment, not a
/// credential, and the payload must roundtrip untouched.
#[test]
fn test_cli_flag_inside_slug_word_is_not_a_secret() {
    let engine = PiiEngine::new(&PiiEntity::ALL);
    let mut session = PiiSession::new(true);
    let payload = "eventos en slugs -preview (todo el historial): 78\n\
                   buyer f93b22eaed x75 | in mediana: 12\n\
                   claves -preview en config: step-5-preview, minimax-m3-preview,\n\
                   minimax-m3.1-flash-preview, gemini-3.5-flash-lite-preview";
    let red = engine.redact_text(payload, &mut session);
    assert_eq!(red, payload, "slug fragments were redacted: {red}");
    assert!(session.is_empty());
    assert_eq!(session.restore_text(&red), payload);
}

/// The restore stage must not demand token boundaries around placeholders
/// the redactor minted itself: the forward pass can leave them glued to
/// identifiers on either side, and a boundary check makes the original
/// permanently unrestorable (the failure that corrupted the session
/// history). Human-authored placeholders keep their boundaries.
#[test]
fn test_glued_secret_placeholder_restores_without_token_boundaries() {
    let mut session = PiiSession::new(true);
    let original = "a1b2c3d4e5f6a7b8";
    let ph = session.get_or_create_placeholder(PiiEntity::Secret, original);
    assert_eq!(
        session.restore_text(&format!("step-5-p{ph}")),
        format!("step-5-p{original}")
    );
    assert_eq!(
        session.restore_text(&format!("{ph}_receipts")),
        format!("{original}_receipts")
    );
    assert_eq!(
        session.restore_text(&format!("id_{ph}status")),
        format!("id_{original}status")
    );
    assert_eq!(
        session.restore_text(&format!("x{ph}")),
        format!("x{original}")
    );
}

/// The incident reached the client through the streaming stage, so the same
/// glued placeholder split across two SSE frames must restore there too.
#[test]
fn test_streaming_restore_of_glued_placeholder_across_frames() {
    use std::collections::HashMap;

    let mut session = PiiSession::new(true);
    let original = "a1b2c3d4e5f6a7b8";
    let ph = session.get_or_create_placeholder(PiiEntity::Secret, original);
    let mapping: HashMap<String, String> = [
        (ph.clone(), original.to_string()),
        (format!("-p{ph}"), format!("-p{original}")),
    ]
    .into_iter()
    .collect();

    let mut stage = PiiRestorationStage::from_mapping(mapping);
    let (head, tail) = ph.split_at(ph.len() / 2);
    let frame1 =
        format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"step-5-p{head}\"}}}}]}}\n\n");
    let frame2 = format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{tail}\"}}}}]}}\n\n");
    // The replacer conservatively buffers a trailing token-shaped candidate
    // until end of stream; the [DONE] frame flushes it.
    let out = stage.process_frame(&frame1)
        + &stage.process_frame(&frame2)
        + &stage.process_frame("data: [DONE]\n\n");
    assert!(
        out.contains(original),
        "glued placeholder not restored across frames: {out}"
    );
    assert!(
        !out.contains("sec_"),
        "placeholder survived the stream: {out}"
    );
}

#[test]
fn test_bearer_and_basic_auth_redaction_is_case_insensitive() {
    let engine = PiiEngine::new(&[PiiEntity::Secret]);
    let cases = [
        "Authorization: bearer tok_secret_value_1234567890",
        "Authorization: BEARER tok_secret_value_1234567890",
        "Authorization: basic dXNlcjpzZWNyZXRwYXNzd29yZA==",
        "Authorization: BASIC dXNlcjpzZWNyZXRwYXNzd29yZA==",
    ];
    for input in cases {
        let mut session = PiiSession::new(true);
        let redacted = engine.redact_text(input, &mut session);
        assert_ne!(redacted, input, "expected redaction for: {input}");
        assert_eq!(session.restore_text(&redacted), input);
    }
}
