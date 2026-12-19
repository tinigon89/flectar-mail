//! Label changes the queue holds for single messages, sent to Gmail as one
//! messages.batchModify where consecutive ones change the same labels. An
//! agent that files away a thousand messages then costs Gmail one request.

use super::*;

/// The most messages one messages.batchModify changes.
pub(super) const ACTION_BATCH_SIZE: usize = 1000;

impl GmailApi {
    /// Adds `add` and takes `remove` off every message of `ids`, Gmail's
    /// message ids, at most [`ACTION_BATCH_SIZE`] of them.
    pub(super) async fn batch_modify(
        &self,
        ids: &[String],
        add: &[String],
        remove: &[String],
    ) -> Result<()> {
        self.post_json(
            &format!("{}/messages/batchModify", self.batch_base),
            &json!({ "ids": ids, "addLabelIds": add, "removeLabelIds": remove }),
            cost::MESSAGES_BATCH_MODIFY,
        )
        .await
        .map(|_| ())
    }

    /// The same account, sending its batches to a stand-in at `origin`.
    #[cfg(test)]
    pub(super) fn with_batch_base(mut self, origin: &str) -> Self {
        self.batch_base = format!("{origin}/gmail/v1/users/me");
        self
    }
}

#[cfg(test)]
#[path = "batch_tests.rs"]
mod tests;
