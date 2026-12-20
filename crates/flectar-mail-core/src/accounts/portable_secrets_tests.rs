use super::*;
use crate::Core;
use crate::accounts::credentials::{self, DevelopmentFileCredentialStore, Slot};
use crate::config::Paths;
use std::sync::Arc;

/// A core whose secrets live in a file in `directory`.
pub(super) async fn core(directory: &tempfile::TempDir) -> Core {
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        directory.path().join("credentials.json"),
    ));
    Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
        .await
        .unwrap()
}

/// Add account `id` with `email`, signing in as `provider`/`auth_kind`.
pub(super) async fn add_account(
    core: &Core,
    id: i64,
    email: &str,
    provider: &str,
    auth_kind: &str,
    settings_json: &str,
) {
    let (email, provider, auth_kind, settings_json) = (
        email.to_owned(),
        provider.to_owned(),
        auth_kind.to_owned(),
        settings_json.to_owned(),
    );
    core.db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO accounts (id, email, provider, auth_kind, username,
                 incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                 mail_protocol, settings_json)
                 VALUES (?1, ?2, ?3, ?4, ?2, 'h', 993, 'h', 587, 0,
                         CASE ?3 WHEN 'gmail' THEN 'gmail' ELSE 'imap' END, ?5)",
                rusqlite::params![id, email, provider, auth_kind, settings_json],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

pub(super) const PLAIN: &str = r#"{"connection":{"incomingSecurity":"tls","smtpSecurity":"tls"}}"#;

pub(super) async fn put(core: &Core, account_id: i64, slot: Slot, secret: &str) {
    credentials::store_async(
        core.credentials.clone(),
        account_id,
        slot,
        secret.to_owned(),
    )
    .await
    .unwrap();
}

pub(super) async fn get(core: &Core, account_id: i64, slot: Slot) -> Option<String> {
    credentials::load_async(core.credentials.clone(), account_id, slot)
        .await
        .ok()
}

fn secrets_of<'a>(
    gathered: &'a PortableSecrets,
    email: &str,
) -> Option<&'a BTreeMap<String, String>> {
    gathered
        .accounts
        .iter()
        .find(|account| account.email == email)
        .map(|account| &account.secrets)
}

#[tokio::test]
async fn a_password_account_takes_its_password_and_smtp_password() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    add_account(&core, 1, "me@example.com", "generic", "password", PLAIN).await;
    put(&core, 1, Slot::Password, "p1").await;
    put(&core, 1, Slot::SmtpPassword, "s1").await;

    let gathered = core.portable_secrets().await.unwrap();

    let secrets = secrets_of(&gathered, "me@example.com").unwrap();
    assert_eq!(secrets.get("password").map(String::as_str), Some("p1"));
    assert_eq!(secrets.get("smtp_password").map(String::as_str), Some("s1"));
    assert_eq!(secrets.len(), 2);
}

#[tokio::test]
async fn a_gmail_sign_in_goes_as_its_bundle() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    add_account(&core, 1, "me@gmail.com", "gmail", "oauth2", PLAIN).await;
    put(&core, 1, Slot::OAuthBundle, "bundle").await;
    put(&core, 1, Slot::Password, "stray").await;

    let gathered = core.portable_secrets().await.unwrap();

    let secrets = secrets_of(&gathered, "me@gmail.com").unwrap();
    assert_eq!(
        secrets.get("oauth_bundle").map(String::as_str),
        Some("bundle")
    );
    assert!(!secrets.contains_key("password"));
}

#[tokio::test]
async fn a_generic_oauth_sign_in_stays_home() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    add_account(&core, 1, "me@fastmail.com", "generic", "oauth2", PLAIN).await;
    put(&core, 1, Slot::OAuthBundle, "bundle").await;

    let gathered = core.portable_secrets().await.unwrap();

    assert!(secrets_of(&gathered, "me@fastmail.com").is_none());
}

#[tokio::test]
async fn a_sign_in_only_in_old_slots_stays_home() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    add_account(&core, 1, "me@gmail.com", "gmail", "oauth2", PLAIN).await;
    put(&core, 1, Slot::RefreshToken, "old-refresh").await;

    let gathered = core.portable_secrets().await.unwrap();

    assert!(secrets_of(&gathered, "me@gmail.com").is_none());
    // Gathering only reads: nothing moved into a bundle.
    assert_eq!(get(&core, 1, Slot::OAuthBundle).await, None);
    assert_eq!(
        get(&core, 1, Slot::RefreshToken).await.as_deref(),
        Some("old-refresh")
    );
}

#[tokio::test]
async fn a_shared_mailbox_has_nothing_of_its_own() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    add_account(
        &core,
        1,
        "team@contoso.com",
        "microsoft",
        "oauth2",
        r#"{"connection":{"incomingSecurity":"tls","smtpSecurity":"tls","oauthLoginEmail":"me@contoso.com"}}"#,
    )
    .await;
    put(&core, 1, Slot::OAuthBundle, "bundle").await;

    let gathered = core.portable_secrets().await.unwrap();

    assert!(secrets_of(&gathered, "team@contoso.com").is_none());
}

#[tokio::test]
async fn empty_slots_are_left_out() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    add_account(&core, 1, "me@example.com", "generic", "password", PLAIN).await;

    let gathered = core.portable_secrets().await.unwrap();

    assert!(gathered.accounts.is_empty());
    assert!(gathered.app.is_empty());
}

#[tokio::test]
async fn app_keys_go_along() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    put(&core, 0, Slot::AiApiKey, "ai").await;
    put(&core, 0, Slot::DeeplKey, "deepl").await;

    let gathered = core.portable_secrets().await.unwrap();

    assert_eq!(
        gathered.app.get("ai_api_key").map(String::as_str),
        Some("ai")
    );
    assert_eq!(
        gathered.app.get("deepl_key").map(String::as_str),
        Some("deepl")
    );
    assert!(!gathered.app.contains_key("libretranslate_key"));
}

#[test]
fn secrets_serialize_as_the_spec_shows() {
    let secrets = PortableSecrets {
        accounts: vec![AccountSecrets {
            email: "a@gmail.com".into(),
            secrets: BTreeMap::from([("oauth_bundle".into(), "b".into())]),
        }],
        app: BTreeMap::from([("ai_api_key".into(), "k".into())]),
    };
    assert_eq!(
        serde_json::to_value(&secrets).unwrap(),
        serde_json::json!({
            "accounts": [{ "email": "a@gmail.com", "secrets": { "oauth_bundle": "b" } }],
            "app": { "ai_api_key": "k" }
        })
    );
}
