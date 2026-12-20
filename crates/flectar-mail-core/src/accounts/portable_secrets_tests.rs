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

async fn set_state(core: &Core, account_id: i64, state: &str) {
    let state = state.to_owned();
    core.db
        .write(move |conn| {
            conn.execute(
                "UPDATE accounts SET sync_state = ?1 WHERE id = ?2",
                rusqlite::params![state, account_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

async fn state(core: &Core, account_id: i64) -> String {
    core.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT sync_state FROM accounts WHERE id = ?1",
                [account_id],
                |row| row.get::<_, String>(0),
            )?)
        })
        .await
        .unwrap()
}

fn carrying(email: &str, secrets: &[(&str, &str)]) -> PortableSecrets {
    PortableSecrets {
        accounts: vec![AccountSecrets {
            email: email.into(),
            secrets: secrets
                .iter()
                .map(|(slot, secret)| ((*slot).to_owned(), (*secret).to_owned()))
                .collect(),
        }],
        app: BTreeMap::new(),
    }
}

#[tokio::test]
async fn a_restored_password_account_signs_in() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    add_account(&core, 7, "me@example.com", "generic", "password", PLAIN).await;
    set_state(&core, 7, "needs_reauth").await;

    let report = core
        .install_portable_secrets(
            &carrying("me@example.com", &[("password", "p1")]),
            &["me@example.com".into()],
            false,
        )
        .await
        .unwrap();

    assert_eq!(get(&core, 7, Slot::Password).await.as_deref(), Some("p1"));
    assert_ne!(state(&core, 7).await, "needs_reauth");
    assert_eq!(
        report,
        SignInReport {
            signed_in: 1,
            needs_sign_in: 0
        }
    );
}

#[tokio::test]
async fn a_working_account_keeps_its_own_password() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    add_account(&core, 1, "me@example.com", "generic", "password", PLAIN).await;
    put(&core, 1, Slot::Password, "old").await;

    core.install_portable_secrets(
        &carrying("me@example.com", &[("password", "new")]),
        &["me@example.com".into()],
        false,
    )
    .await
    .unwrap();

    assert_eq!(get(&core, 1, Slot::Password).await.as_deref(), Some("old"));
}

#[tokio::test]
async fn an_account_waiting_for_sign_in_takes_it_from_the_file() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    add_account(&core, 1, "me@example.com", "generic", "password", PLAIN).await;
    put(&core, 1, Slot::Password, "old").await;
    set_state(&core, 1, "needs_reauth").await;

    core.install_portable_secrets(
        &carrying("me@example.com", &[("password", "new")]),
        &["me@example.com".into()],
        false,
    )
    .await
    .unwrap();

    assert_eq!(get(&core, 1, Slot::Password).await.as_deref(), Some("new"));
}

#[tokio::test]
async fn accounts_match_by_mailbox_not_id() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    add_account(&core, 42, "ab@gmail.com", "generic", "password", PLAIN).await;
    set_state(&core, 42, "needs_reauth").await;

    core.install_portable_secrets(
        &carrying("A.B@gmail.com", &[("password", "p1")]),
        &["A.B@gmail.com".into()],
        false,
    )
    .await
    .unwrap();

    assert_eq!(get(&core, 42, Slot::Password).await.as_deref(), Some("p1"));
}

#[tokio::test]
async fn secrets_for_unknown_addresses_are_ignored() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    add_account(&core, 1, "me@example.com", "generic", "password", PLAIN).await;
    set_state(&core, 1, "needs_reauth").await;

    let report = core
        .install_portable_secrets(
            &carrying("someone@else.com", &[("password", "p1")]),
            &["someone@else.com".into()],
            false,
        )
        .await
        .unwrap();

    assert_eq!(get(&core, 1, Slot::Password).await, None);
    assert_eq!(report, SignInReport::default());
}

#[tokio::test]
async fn a_gmail_bundle_installs_and_resumes() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    add_account(&core, 3, "me@gmail.com", "gmail", "oauth2", PLAIN).await;
    set_state(&core, 3, "needs_reauth").await;

    let report = core
        .install_portable_secrets(
            &carrying("me@gmail.com", &[("oauth_bundle", "bundle")]),
            &["me@gmail.com".into()],
            false,
        )
        .await
        .unwrap();

    assert_eq!(
        get(&core, 3, Slot::OAuthBundle).await.as_deref(),
        Some("bundle")
    );
    assert_eq!(report.signed_in, 1);
}

#[tokio::test]
async fn only_the_accounts_own_kind_installs() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    add_account(&core, 1, "me@example.com", "generic", "password", PLAIN).await;
    set_state(&core, 1, "needs_reauth").await;

    core.install_portable_secrets(
        &carrying("me@example.com", &[("oauth_bundle", "bundle")]),
        &["me@example.com".into()],
        false,
    )
    .await
    .unwrap();

    assert_eq!(get(&core, 1, Slot::OAuthBundle).await, None);
    assert_eq!(state(&core, 1).await, "needs_reauth");
}

#[tokio::test]
async fn app_keys_follow_restored_preferences() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    put(&core, 0, Slot::AiApiKey, "mine").await;
    let mut secrets = PortableSecrets::default();
    secrets.app.insert("ai_api_key".into(), "theirs".into());

    core.install_portable_secrets(&secrets, &[], false)
        .await
        .unwrap();
    assert_eq!(get(&core, 0, Slot::AiApiKey).await.as_deref(), Some("mine"));

    core.install_portable_secrets(&secrets, &[], true)
        .await
        .unwrap();
    assert_eq!(
        get(&core, 0, Slot::AiApiKey).await.as_deref(),
        Some("theirs")
    );
}

/// A credential store that can't keep anything for one account.
struct FailingFor {
    account_id: i64,
    inner: DevelopmentFileCredentialStore,
}

impl credentials::CredentialStore for FailingFor {
    fn store(&self, account_id: i64, slot: Slot, secret: &str) -> crate::error::Result<()> {
        if account_id == self.account_id {
            return Err(crate::error::CoreError::CredentialStoreUnavailable(
                "locked".into(),
            ));
        }
        self.inner.store(account_id, slot, secret)
    }
    fn load(&self, account_id: i64, slot: Slot) -> crate::error::Result<String> {
        self.inner.load(account_id, slot)
    }
    fn delete(&self, account_id: i64, slot: Slot) -> crate::error::Result<()> {
        self.inner.delete(account_id, slot)
    }
    fn delete_all(&self, account_id: i64) -> crate::error::Result<()> {
        self.inner.delete_all(account_id)
    }
}

#[tokio::test]
async fn a_failing_store_leaves_that_account_waiting() {
    let directory = tempfile::tempdir().unwrap();
    let credentials = Arc::new(FailingFor {
        account_id: 1,
        inner: DevelopmentFileCredentialStore::new(directory.path().join("credentials.json")),
    });
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
            .await
            .unwrap();
    add_account(&core, 1, "one@example.com", "generic", "password", PLAIN).await;
    add_account(&core, 2, "two@example.com", "generic", "password", PLAIN).await;
    set_state(&core, 1, "needs_reauth").await;
    set_state(&core, 2, "needs_reauth").await;
    let mut secrets = carrying("one@example.com", &[("password", "p1")]);
    secrets.accounts.push(AccountSecrets {
        email: "two@example.com".into(),
        secrets: BTreeMap::from([("password".into(), "p2".into())]),
    });

    let report = core
        .install_portable_secrets(
            &secrets,
            &["one@example.com".into(), "two@example.com".into()],
            false,
        )
        .await
        .unwrap();

    assert_eq!(state(&core, 1).await, "needs_reauth");
    assert_eq!(get(&core, 2, Slot::Password).await.as_deref(), Some("p2"));
    assert_eq!(
        report,
        SignInReport {
            signed_in: 1,
            needs_sign_in: 1
        }
    );
}

#[tokio::test]
async fn a_working_account_on_old_sign_in_slots_keeps_them() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    add_account(&core, 3, "me@gmail.com", "gmail", "oauth2", PLAIN).await;
    put(&core, 3, Slot::RefreshToken, "its-own").await;

    let report = core
        .install_portable_secrets(
            &carrying("me@gmail.com", &[("oauth_bundle", "bundle")]),
            &["me@gmail.com".into()],
            false,
        )
        .await
        .unwrap();

    assert_eq!(get(&core, 3, Slot::OAuthBundle).await, None);
    assert_eq!(
        get(&core, 3, Slot::RefreshToken).await.as_deref(),
        Some("its-own")
    );
    assert_eq!(report.signed_in, 1);
}

/// A store that can't be read for one account just now, though it takes
/// writes.
struct UnreadableFor {
    account_id: i64,
    inner: DevelopmentFileCredentialStore,
}

impl credentials::CredentialStore for UnreadableFor {
    fn store(&self, account_id: i64, slot: Slot, secret: &str) -> crate::error::Result<()> {
        self.inner.store(account_id, slot, secret)
    }
    fn load(&self, account_id: i64, slot: Slot) -> crate::error::Result<String> {
        if account_id == self.account_id {
            return Err(crate::error::CoreError::CredentialStoreUnavailable(
                "timed out".into(),
            ));
        }
        self.inner.load(account_id, slot)
    }
    fn delete(&self, account_id: i64, slot: Slot) -> crate::error::Result<()> {
        self.inner.delete(account_id, slot)
    }
    fn delete_all(&self, account_id: i64) -> crate::error::Result<()> {
        self.inner.delete_all(account_id)
    }
}

#[tokio::test]
async fn a_working_account_the_store_cannot_read_is_left_alone() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("credentials.json");
    let credentials = Arc::new(UnreadableFor {
        account_id: 1,
        inner: DevelopmentFileCredentialStore::new(file.clone()),
    });
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
            .await
            .unwrap();
    add_account(&core, 1, "one@example.com", "generic", "password", PLAIN).await;

    core.install_portable_secrets(
        &carrying("one@example.com", &[("password", "from-the-file")]),
        &["one@example.com".into()],
        false,
    )
    .await
    .unwrap();

    use credentials::CredentialStore;
    assert!(
        DevelopmentFileCredentialStore::new(file)
            .load(1, Slot::Password)
            .is_err()
    );
}
