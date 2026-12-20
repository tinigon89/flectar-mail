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

#[cfg(test)]
#[path = "portable_secrets_tests.rs"]
mod tests;
