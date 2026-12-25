use lr_abstractions::fakes::MemorySecrets;
use lr_abstractions::{Level, Record, Role, SecretSource};
use lr_core::Timestamp;
use lr_obs::redact::{
    RedactingSecrets, Redactor, BUILTIN_FIELDS, MAX_FIELDS, MAX_FIELD_BYTES, MAX_MESSAGE_BYTES,
    MAX_SECRETS, MIN_SECRET_LEN, TRUNCATED,
};
use lr_obs::MASK;
use std::sync::Arc;

fn record(message: &str) -> Record {
    Record::new(
        Timestamp(1_700_000_000_000),
        Level::Info,
        Role::Runner,
        "agent",
        message,
    )
}

fn plain() -> Redactor {
    Redactor::new(&[])
}

fn value_of<'a>(r: &'a Record, name: &str) -> &'a str {
    &r.fields.iter().find(|(n, _)| n == name).unwrap().1
}

#[test]
fn secret_values_redacted() {
    let redactor = plain();
    redactor.protect("s3cr3t-value");
    let mut input = record("using s3cr3t-value now").field("note", "x=s3cr3t-value;");
    input.component = "agent s3cr3t-value".into();
    input.machine_id = "m-s3cr3t-value".into();
    let out = redactor.redact(&input);
    let r = out.record();
    assert_eq!(r.message, format!("using {MASK} now"));
    assert_eq!(value_of(r, "note"), format!("x={MASK};"));
    assert_eq!(r.component, format!("agent {MASK}"));
    assert_eq!(r.machine_id, format!("m-{MASK}"));
}

#[test]
fn secret_shorter_than_minimum_is_not_registered() {
    assert_eq!(MIN_SECRET_LEN, 4);
    let redactor = plain();
    redactor.protect("abc");
    redactor.protect("wxyz");
    assert_eq!(redactor.redact_text("abc wxyz"), format!("abc {MASK}"));
}

#[test]
fn longer_overlapping_secret_masked_whole() {
    let redactor = plain();
    redactor.protect("abcd");
    redactor.protect("abcdefgh");
    assert_eq!(redactor.redact_text("[abcdefgh]"), format!("[{MASK}]"));
}

#[test]
fn secret_registry_is_bounded_and_evicts_oldest() {
    assert_eq!(MAX_SECRETS, 4096);
    let redactor = plain();
    for n in 0..=MAX_SECRETS {
        redactor.protect(&format!("value-{n:05}"));
    }
    assert_eq!(redactor.secrets(), MAX_SECRETS);
    assert_eq!(redactor.redact_text("value-00000"), "value-00000");
    assert_eq!(redactor.redact_text("value-04096"), MASK);
    redactor.protect("value-04096");
    assert_eq!(redactor.redact_text("value-00001"), MASK);
}

#[test]
fn builtin_sensitive_field_list_is_exact() {
    assert_eq!(
        BUILTIN_FIELDS,
        &[
            "token",
            "key",
            "password",
            "passwd",
            "secret",
            "authorization",
            "auth",
            "cookie",
            "credential",
            "credentials",
            "command",
            "env",
            "environment",
            "join_code",
        ]
    );
}

#[test]
fn builtin_sensitive_fields_are_masked_whole() {
    let redactor = plain();
    for name in BUILTIN_FIELDS {
        let out = redactor.redact(&record("m").field(name, "visible value"));
        assert_eq!(value_of(out.record(), name), MASK, "field {name}");
    }
}

#[test]
fn configured_fields_extend_builtin_list() {
    let redactor = Redactor::new(&["ssn".to_string()]);
    let out = redactor.redact(&record("m").field("ssn", "1").field("token", "2"));
    assert_eq!(value_of(out.record(), "ssn"), MASK);
    assert_eq!(value_of(out.record(), "token"), MASK);
    redactor.set_fields(&[]);
    assert!(!redactor.is_sensitive_field("ssn"));
    assert!(redactor.is_sensitive_field("token"));
}

#[test]
fn the_name_of_a_missing_secret_survives_in_a_field_called_missing() {
    let redactor = plain();
    assert!(redactor.is_sensitive_field("secret"));
    assert!(redactor.is_sensitive_field("secret_name"));
    assert!(!redactor.is_sensitive_field("missing"));
    let out = redactor.redact(&record("secret unavailable").field("missing", "signing_key"));
    assert_eq!(value_of(out.record(), "missing"), "signing_key");
}

#[test]
fn field_names_match_by_segment_case_insensitively() {
    let redactor = plain();
    for name in [
        "api_token",
        "X-Api-Key",
        "privateKey",
        "AUTHORIZATION",
        "db.password",
        "runner_join_code",
        "private_key",
    ] {
        assert!(redactor.is_sensitive_field(name), "{name}");
    }
    for name in [
        "exit_code",
        "monkey",
        "tokens_used",
        "job_id",
        "host",
        "code",
    ] {
        assert!(!redactor.is_sensitive_field(name), "{name}");
    }
}

#[test]
fn job_output_names_the_rule_that_masked_a_value_and_structured_text_does_not() {
    let r = plain();
    assert_eq!(
        r.redact_job_text("debug command: cargo test --all"),
        format!("debug command: {MASK}(name: command)")
    );
    assert_eq!(
        r.redact_job_text("GET /x?api_key=zz&page=1 token=abc def"),
        format!("GET /x?api_key={MASK}(name: api_key)&page=1 token={MASK}(name: token) def")
    );
    assert_eq!(
        r.redact_text("debug command: cargo test --all"),
        format!("debug command: {MASK}")
    );
    r.protect("hunter2hunter2");
    assert_eq!(
        r.redact_job_text("x hunter2hunter2 y"),
        format!("x {MASK} y"),
        "a registered value has no name"
    );
    assert_eq!(r.redact_job_text("the token expired"), "the token expired");
    assert_eq!(
        r.redact_job_text("home step\napi_token=hunter2hunter2\n"),
        format!("home step\napi_token={MASK}(name: api_token)\n")
    );
}

#[test]
fn key_value_pairs_in_text_are_masked() {
    let r = plain();
    assert_eq!(r.redact_text("token=abc def"), format!("token={MASK} def"));
    assert_eq!(
        r.redact_text("bad password: hunter2, retry\nnext"),
        format!("bad password: {MASK}\nnext")
    );
    assert_eq!(
        r.redact_text(r#"{"secret":"x y","ok":"1"}"#),
        format!(r#"{{"secret":"{MASK}","ok":"1"}}"#)
    );
    assert_eq!(
        r.redact_text("GET /x?api_key=zz&page=1"),
        format!("GET /x?api_key={MASK}&page=1")
    );
    assert_eq!(r.redact_text("the token expired"), "the token expired");
}

#[test]
fn a_path_separator_is_not_a_key_value_separator() {
    let r = plain();
    for text in [
        "test env_clean::the_environment_is_cleared ... ok",
        "test token::refresh ... FAILED",
        "lr_exec::env::tests::passes_through",
        "panicked at auth::session: boom",
    ] {
        assert_eq!(r.redact_text(text), text);
        assert_eq!(r.redact_job_text(text), text);
    }
    assert_eq!(r.redact_text("env: value"), format!("env: {MASK}"));
    assert_eq!(r.redact_text("token: value"), format!("token: {MASK}"));
    assert_eq!(
        r.redact_text("a::token: value"),
        format!("a::token: {MASK}")
    );
}

#[test]
fn a_source_position_is_not_a_key_value_pair() {
    let r = plain();
    for text in [
        "panicked at src/env.rs:12:5:",
        "panicked at crates\\lr-hub\\src\\token.rs:7:9:\nassertion failed",
        "tests/auth.rs:10: expected 1",
        "  --> src/secret.rs:3:1",
        "(web/src/auth.test.ts:41:7)",
        "at secrets.py:8",
    ] {
        assert_eq!(r.redact_text(text), text);
        assert_eq!(r.redact_job_text(text), text);
    }
    assert_eq!(
        r.redact_text("src/env.rs:12: token: value"),
        format!("src/env.rs:12: token: {MASK}")
    );
    for (text, masked) in [
        ("env: 12", "env: "),
        ("env.rs: 12", "env.rs: "),
        ("env.rs:hunter2", "env.rs:"),
        ("env.rs:12abc", "env.rs:"),
        ("token:12:5", "token:"),
        ("db.password:12", "db.password:"),
    ] {
        assert_eq!(r.redact_text(text), format!("{masked}{MASK}"));
    }
}

#[test]
fn nested_values_of_sensitive_keys_are_masked_whole() {
    let r = plain();
    assert_eq!(
        r.redact_text(r#"spec "env": {"A":"1","B":{"C":"2"}} tail"#),
        format!(r#"spec "env": {MASK} tail"#)
    );
    assert_eq!(
        r.redact_text("command=[\"sh\", \"-c\"] next"),
        format!("command={MASK} next")
    );
}

#[test]
fn authorization_header_and_bearer_tokens_are_masked() {
    let r = plain();
    let out = r.redact_text("Authorization: Bearer abc.def-ghi");
    assert!(!out.contains("abc.def-ghi"), "{out}");
    assert_eq!(
        r.redact_text("sent bearer XYZ123 ok"),
        format!("sent bearer {MASK} ok")
    );
    assert_eq!(r.redact_text("Basic dXNlcjpwdw=="), format!("Basic {MASK}"));
}

#[test]
fn join_codes_are_masked() {
    let r = plain();
    assert_eq!(
        r.redact_text("use lrj1.AAAA.bb-_.CC9 to join"),
        format!("use {MASK} to join")
    );
    assert_eq!(r.redact_text("xlrj1.abc"), "xlrj1.abc");
}

#[test]
fn private_key_blocks_are_masked() {
    let r = plain();
    let pem = "k: -----BEGIN PRIVATE KEY-----\nMIIabc\n-----END PRIVATE KEY----- done";
    assert_eq!(r.redact_text(pem), format!("k: {MASK} done"));
    let open = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3Bl";
    assert_eq!(r.redact_text(open), MASK);
    let cert = "-----BEGIN CERTIFICATE-----\nMIIx\n-----END CERTIFICATE-----";
    assert_eq!(r.redact_text(cert), cert);
}

#[test]
fn url_credentials_are_masked() {
    let r = plain();
    assert_eq!(
        r.redact_text("fetch https://user:pw@host/x failed"),
        format!("fetch https://{MASK}@host/x failed")
    );
    assert_eq!(r.redact_text("https://host/x@y"), "https://host/x@y");
}

#[test]
fn limits_are_exact() {
    assert_eq!(MAX_MESSAGE_BYTES, 16 * 1024);
    assert_eq!(MAX_FIELD_BYTES, 4 * 1024);
    assert_eq!(MAX_FIELDS, 64);
}

#[test]
fn long_values_truncated_after_redaction() {
    let redactor = plain();
    let secret = "zz-secret-zz";
    redactor.protect(secret);
    let prefix = "a".repeat(MAX_MESSAGE_BYTES - 4);
    let edge = redactor.redact(&record(&format!("{prefix}{secret}")));
    assert_eq!(edge.record().message, format!("{prefix}{MASK}"));
    let message = "b".repeat(MAX_MESSAGE_BYTES + 1);
    let mut input = record(&message).field("note", &"é".repeat(MAX_FIELD_BYTES));
    for n in 0..MAX_FIELDS + 5 {
        input = input.field(&format!("f{n}"), "v");
    }
    let out = redactor.redact(&input);
    let r = out.record();
    assert_eq!(
        r.message,
        format!("{}{TRUNCATED}", "b".repeat(MAX_MESSAGE_BYTES))
    );
    let note = value_of(r, "note");
    assert!(note.ends_with(TRUNCATED));
    assert!(note.len() <= MAX_FIELD_BYTES + TRUNCATED.len());
    assert_eq!(r.fields.len(), MAX_FIELDS);
}

#[test]
fn short_values_are_not_truncated() {
    let redactor = plain();
    let message = "a".repeat(MAX_MESSAGE_BYTES);
    let out = redactor.redact(&record(&message));
    assert_eq!(out.record().message, message);
}

#[tokio::test]
async fn redacting_secrets_registers_every_fetched_value() {
    let store = MemorySecrets::new();
    store.insert("registry_auth", "tok-12345");
    let redactor = Arc::new(plain());
    let secrets = RedactingSecrets::new(store, redactor.clone());
    let value = secrets.get("registry_auth").await.unwrap();
    assert_eq!(value.expose(), "tok-12345");
    assert_eq!(redactor.redact_text("got tok-12345"), format!("got {MASK}"));
    assert!(secrets.get("missing").await.is_err());
}

#[test]
fn redaction_cost_is_bounded_with_many_secrets_and_a_huge_message() {
    let redactor = plain();
    for n in 0..MAX_SECRETS {
        redactor.protect(&format!("secret-value-{n:05}"));
    }
    let huge = "x".repeat(1024 * 1024);
    let input = record(&huge).field("note", &huge);
    let started = std::time::Instant::now();
    for _ in 0..3 {
        let out = redactor.redact(&input);
        assert!(out.record().message.len() <= MAX_MESSAGE_BYTES + TRUNCATED.len());
    }
    let elapsed = started.elapsed();
    assert!(elapsed < std::time::Duration::from_secs(10), "{elapsed:?}");
}

#[test]
fn overlapping_secrets_leave_no_tail() {
    let redactor = plain();
    redactor.protect("abcdef");
    redactor.protect("defghi");
    assert_eq!(redactor.redact_text("[abcdefghi]"), format!("[{MASK}]"));
    assert_eq!(
        redactor.redact_text("defghi abcdef"),
        format!("{MASK} {MASK}")
    );
}

#[test]
fn secret_straddling_the_input_cap_cannot_leak_a_prefix() {
    let redactor = plain();
    let secret = "s1-xxxxxxxxxxxxxxxxx";
    assert_eq!(secret.len(), 20);
    redactor.protect(secret);
    let message = secret.repeat(1000);
    let out = redactor.redact(&record(&message));
    let m = &out.record().message;
    assert!(!m.contains("s1-"), "{}", &m[m.len().saturating_sub(40)..]);
    assert!(m.ends_with(TRUNCATED));
}

#[test]
fn authorization_values_are_masked_to_the_end_of_the_line() {
    let r = plain();
    assert_eq!(
        r.redact_text("Authorization: token ghp_abcdef123\nnext"),
        format!("Authorization: {MASK}\nnext")
    );
    assert_eq!(
        r.redact_text("authorization: Digest username=\"u\", response=\"abc\""),
        format!("authorization: {MASK}")
    );
    assert_eq!(
        r.redact_text("Proxy-Authorization: Basic abc"),
        format!("Proxy-Authorization: {MASK}")
    );
}

#[test]
fn debug_escaped_json_is_masked() {
    let r = plain();
    assert_eq!(
        r.redact_text(r#"{\"token\":\"abc def\",\"ok\":1}"#),
        format!(r#"{{\"token\":\"{MASK}\",\"ok\":1}}"#)
    );
}

#[test]
fn colon_values_are_masked_to_the_end_of_the_value() {
    let r = plain();
    assert_eq!(
        r.redact_text("password: my pass phrase\nnext"),
        format!("password: {MASK}\nnext")
    );
    assert_eq!(r.redact_text("token=abc def"), format!("token={MASK} def"));
    assert_eq!(
        r.redact_text("bearer=abc123 rest"),
        format!("bearer={MASK} rest")
    );
}

#[test]
fn acronyms_digits_and_name_families_are_sensitive() {
    let r = plain();
    for name in [
        "APIKey",
        "token2",
        "PGPASSWORD",
        "accesstoken",
        "dbPwd",
        "passphrase",
        "x_bearer",
        "OAuthHeader",
        "clientSecretValue",
        "my-credential-id",
    ] {
        assert!(r.is_sensitive_field(name), "{name}");
    }
}

#[test]
fn documented_false_positive_guards_are_not_masked() {
    use lr_obs::redact::NOT_SENSITIVE;
    assert_eq!(
        NOT_SENSITIVE,
        &[
            "tokens_used",
            "author",
            "authority",
            "unauthorized",
            "authenticated"
        ]
    );
    let r = plain();
    for name in NOT_SENSITIVE
        .iter()
        .chain(&["exit_code", "keyboard", "monkey", "job_id"])
    {
        assert!(!r.is_sensitive_field(name), "{name}");
    }
    assert_eq!(
        r.redact_text("unauthorized: peer rejected"),
        "unauthorized: peer rejected"
    );
}
