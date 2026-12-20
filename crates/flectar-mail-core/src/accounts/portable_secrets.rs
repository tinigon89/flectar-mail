//! The passwords and sign-ins an account backup carries to another computer,
//! gathered from the credential store when it is written and installed when
//! it is restored.
//!
//! An account's own sign-in goes by the rules Flectar Mail Sync's
//! "Passwords and sign-ins" follow, since both mean one sign-in used on two
//! devices at once: a password, or a Google or Microsoft sign-in that isn't
//! kept by the platform. Other OAuth providers end the whole grant when one
//! refresh token is used from two places, so theirs stay home. A shared
//! mailbox opens with its Outlook account's sign-in and has none of its own.
//! An SMTP password of its own and the app's AI and translation keys go too.

use crate::Core;
use crate::accounts::credentials::{self, Slot};
use crate::accounts::mailbox_key;
use crate::db::repo;
use crate::device_sync::sign_ins::{kind_for, travels};
use crate::error::Result;
use crate::models::AccountConfig;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use zeroize::Zeroize as _;

/// The app's keys that a backup carries, kept under account id 0.
const APP_SLOTS: [Slot; 3] = [Slot::AiApiKey, Slot::DeeplKey, Slot::LibreTranslateKey];

/// What a backup carries, by [`Slot::key`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortableSecrets {
    pub accounts: Vec<AccountSecrets>,
    pub app: BTreeMap<String, String>,
}

/// One account's secrets, found again by its address on the other computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSecrets {
    pub email: String,
    pub secrets: BTreeMap<String, String>,
}

impl Drop for PortableSecrets {
    fn drop(&mut self) {
        for account in &mut self.accounts {
            account
                .secrets
                .values_mut()
                .for_each(|secret| secret.zeroize());
        }
        self.app.values_mut().for_each(|secret| secret.zeroize());
    }
}

/// The slots of `config` a backup carries, its own sign-in first.
fn account_slots(config: &AccountConfig) -> Vec<Slot> {
    if config.is_shared_mailbox() {
        return Vec::new();
    }
    let mut slots = Vec::new();
    if let Some(kind) = kind_for(config.auth_kind, config.provider) {
        slots.push(kind.slot());
    }
    slots.push(Slot::SmtpPassword);
    slots
}

impl Core {
    /// Read the secrets an account backup carries. Only reads: a sign-in
    /// still in the slots older versions used is left where it is, and goes
    /// once the app has moved it on its next refresh.
    pub async fn portable_secrets(&self) -> Result<PortableSecrets> {
        let configs = self
            .db
            .read(|conn| repo::accounts::list_configs(conn))
            .await?;
        let mut gathered = PortableSecrets::default();
        for config in configs {
            let mut secrets = BTreeMap::new();
            for slot in account_slots(&config) {
                let Ok(secret) =
                    credentials::load_async(self.credentials.clone(), config.id, slot).await
                else {
                    continue;
                };
                let own_sign_in =
                    kind_for(config.auth_kind, config.provider).filter(|kind| kind.slot() == slot);
                if secret.is_empty() || own_sign_in.is_some_and(|kind| !travels(kind, &secret)) {
                    continue;
                }
                secrets.insert(slot.key().into_owned(), secret);
            }
            if !secrets.is_empty() {
                gathered.accounts.push(AccountSecrets {
                    email: config.email.clone(),
                    secrets,
                });
            }
        }
        for slot in APP_SLOTS {
            if let Ok(secret) = credentials::load_async(self.credentials.clone(), 0, slot).await
                && !secret.is_empty()
            {
                gathered.app.insert(slot.key().into_owned(), secret);
            }
        }
        Ok(gathered)
    }
}

/// How the accounts a backup restored stand once its secrets are in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SignInReport {
    pub signed_in: usize,
    pub needs_sign_in: usize,
}

const NEEDS_SIGN_IN: &str = "needs_reauth";

impl Core {
    /// Put a backup's secrets into the accounts here that need them: those
    /// waiting for a sign-in, or without a secret of their kind. An account
    /// that works keeps its own. Each account stands alone: one the
    /// credential store can't take stays waiting, and the rest go on.
    ///
    /// No provider is asked whether a sign-in still works. One it rejects
    /// sends its account back to waiting on its first sync, as any sign-in
    /// that stops working does.
    ///
    /// The app's keys go in when `restore_app_keys`, as the restore that
    /// carried them also brought back the settings they belong to. The report
    /// counts the accounts named in `backup_emails`.
    pub async fn install_portable_secrets(
        &self,
        secrets: &PortableSecrets,
        backup_emails: &[String],
        restore_app_keys: bool,
    ) -> Result<SignInReport> {
        let configs = self
            .db
            .read(|conn| repo::accounts::list_configs(conn))
            .await?;
        let by_mailbox = |email: &str| {
            let key = mailbox_key(email);
            configs
                .iter()
                .filter(|config| mailbox_key(&config.email) == key)
                .min_by_key(|config| config.id)
        };
        let states = self.sync_states().await?;
        // What was put in, not what the accounts say afterwards: a resumed
        // account's first sync may already have run, and the report must not
        // depend on how fast.
        let mut installed = std::collections::HashSet::new();
        for account in &secrets.accounts {
            let Some(config) = by_mailbox(&account.email) else {
                continue;
            };
            if config.is_shared_mailbox() {
                continue;
            }
            let Some(kind) = kind_for(config.auth_kind, config.provider) else {
                continue;
            };
            let slot = kind.slot();
            let Some(secret) = account.secrets.get(slot.key().as_ref()) else {
                continue;
            };
            let waiting = states.get(&config.id).map(String::as_str) == Some(NEEDS_SIGN_IN);
            if !travels(kind, secret) || (!waiting && self.keeps_its_own(config.id, slot).await) {
                continue;
            }
            let id = config.id;
            if let Err(error) =
                credentials::store_async(self.credentials.clone(), id, slot, secret.clone()).await
            {
                tracing::warn!(account_id = id, %error, "a restored sign-in could not be kept");
                continue;
            }
            if let Some(smtp) = account.secrets.get(Slot::SmtpPassword.key().as_ref())
                && let Err(error) = credentials::store_async(
                    self.credentials.clone(),
                    id,
                    Slot::SmtpPassword,
                    smtp.clone(),
                )
                .await
            {
                tracing::warn!(account_id = id, %error, "a restored SMTP password could not be kept");
            }
            installed.insert(id);
            if slot == Slot::OAuthBundle {
                self.tokens.invalidate(id).await;
            }
            if waiting && let Err(error) = self.resume_account(id).await {
                tracing::warn!(account_id = id, %error, "a restored account could not resume");
            }
        }
        if restore_app_keys {
            for slot in APP_SLOTS {
                if let Some(secret) = secrets.app.get(slot.key().as_ref())
                    && let Err(error) =
                        credentials::store_async(self.credentials.clone(), 0, slot, secret.clone())
                            .await
                {
                    tracing::warn!(%error, "a restored app key could not be kept");
                }
            }
        }

        let mut counted = std::collections::HashSet::new();
        let mut report = SignInReport::default();
        for email in backup_emails {
            let Some(config) = by_mailbox(email) else {
                continue;
            };
            if !counted.insert(config.id) {
                continue;
            }
            let waited = states.get(&config.id).map(String::as_str) == Some(NEEDS_SIGN_IN);
            if waited && !installed.contains(&config.id) {
                report.needs_sign_in += 1;
            } else {
                report.signed_in += 1;
            }
        }
        Ok(report)
    }

    /// Whether an account that isn't waiting for a sign-in holds one of its
    /// own in `slot`, or in the slots older versions kept OAuth sign-ins in.
    /// A store that can't say right now counts as holding one: a working
    /// account is never overwritten on a guess.
    async fn keeps_its_own(&self, account_id: i64, slot: Slot) -> bool {
        let mut own = vec![slot];
        if slot == Slot::OAuthBundle {
            own.push(Slot::RefreshToken);
        }
        for slot in own {
            match credentials::load_async(self.credentials.clone(), account_id, slot).await {
                Err(error) if credentials::is_missing(&error) => {}
                _ => return true,
            }
        }
        false
    }

    /// Every account's sync state, by id.
    async fn sync_states(&self) -> Result<std::collections::HashMap<i64, String>> {
        self.db
            .read(|conn| {
                Ok(conn
                    .prepare("SELECT id, sync_state FROM accounts")?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }
}

#[cfg(test)]
#[path = "portable_secrets_tests.rs"]
mod tests;
