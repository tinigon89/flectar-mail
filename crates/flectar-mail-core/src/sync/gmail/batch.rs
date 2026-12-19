//! Label changes the queue holds for single messages, sent to Gmail as one
//! messages.batchModify where consecutive ones change the same labels. An
//! agent that files away a thousand messages then costs Gmail one request.

use super::*;

/// The most messages one messages.batchModify changes.
pub(super) const ACTION_BATCH_SIZE: usize = 1000;

/// What a queued action does to one Gmail message's labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LabelChange {
    pub gm_msgid: String,
    pub add: Vec<String>,
    pub remove: Vec<String>,
}

/// The labels `action` changes, when it changes only one message's labels
/// and can go to Gmail in a batch. Actions on a whole conversation, on a
/// draft, or that a batch already failed (`noBatch`) are left to
/// [`super::apply_action`], whose labels these follow.
pub(super) async fn batchable_change(
    ctx: &SyncCtx,
    config: &AccountConfig,
    action: &repo::actions::PendingAction,
) -> Result<Option<LabelChange>> {
    const KINDS: &[&str] = &[
        "mark_read",
        "mark_unread",
        "star",
        "unstar",
        "archive",
        "unarchive",
        "trash",
        "spam",
        "not_spam",
        "add_label",
        "remove_label",
        "move",
    ];
    if action.payload["noBatch"].as_bool() == Some(true) || !KINDS.contains(&action.kind.as_str())
    {
        return Ok(None);
    }
    let Some(local_message_id) = action.message_id else {
        return Ok(None);
    };
    let account_id = config.id;
    let target: Option<(Option<String>, Option<String>, bool)> = ctx
        .db
        .read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT m.gm_msgid, t.gm_thrid, m.is_draft
                     FROM messages m LEFT JOIN threads t ON t.id = m.thread_id
                     WHERE m.id = ?1 AND m.account_id = ?2",
                    params![local_message_id, account_id],
                    |row| {
                        Ok((
                            row.get::<_, Option<String>>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, i64>(2)? != 0,
                        ))
                    },
                )
                .optional()?)
        })
        .await?;
    let Some((Some(gm_msgid), gm_thrid, false)) = target else {
        return Ok(None);
    };
    let whole_conversation = conversation_scope(gm_thrid, &action.payload).is_some();
    if whole_conversation && !matches!(action.kind.as_str(), "star" | "unstar") {
        return Ok(None);
    }

    let mut add = Vec::<String>::new();
    let mut remove = Vec::<String>::new();
    match action.kind.as_str() {
        "mark_read" => remove.push("UNREAD".into()),
        "mark_unread" => add.push("UNREAD".into()),
        "star" => add.push("STARRED".into()),
        "unstar" => remove.push("STARRED".into()),
        "archive" => remove.push("INBOX".into()),
        "unarchive" => add.push("INBOX".into()),
        "trash" => add.push("TRASH".into()),
        "spam" => {
            add.push("SPAM".into());
            remove.extend(["INBOX".into(), "TRASH".into()]);
        }
        "not_spam" => {
            add.push("INBOX".into());
            remove.push("SPAM".into());
        }
        "add_label" | "remove_label" => {
            let local_label_id = action.payload["labelId"]
                .as_i64()
                .ok_or_else(|| CoreError::Other("label action omitted labelId".into()))?;
            let provider_id = provider_label_for_action(ctx, config, local_label_id).await?;
            if action.kind == "add_label" {
                add.push(provider_id);
            } else {
                remove.push(provider_id);
            }
        }
        "move" => {
            let Some(target_folder) = action.payload["targetFolderId"].as_i64() else {
                return Ok(None);
            };
            let source_folder = action.payload["srcFolderId"].as_i64();
            let (target_role, target_provider, source_provider) = ctx
                .db
                .read(move |conn| {
                    let label_of = |folder_id: i64| {
                        conn.query_row(
                            "SELECT provider_id FROM gmail_labels
                             WHERE account_id = ?1 AND folder_id = ?2",
                            params![account_id, folder_id],
                            |row| row.get::<_, String>(0),
                        )
                        .optional()
                    };
                    let target_role: Option<String> = conn
                        .query_row(
                            "SELECT role FROM folders WHERE id = ?1",
                            params![target_folder],
                            |row| row.get(0),
                        )
                        .optional()?
                        .flatten();
                    let target_provider = label_of(target_folder)?;
                    let source_provider = match source_folder {
                        Some(folder_id) => label_of(folder_id)?,
                        None => None,
                    };
                    Ok((target_role, target_provider, source_provider))
                })
                .await?;
            match target_role.as_deref() {
                Some(roles::ARCHIVE) => remove.push("INBOX".into()),
                Some(roles::INBOX) => add.push("INBOX".into()),
                Some(roles::TRASH) => add.push("TRASH".into()),
                Some(roles::SPAM) => {
                    add.push("SPAM".into());
                    remove.push("INBOX".into());
                }
                _ => {
                    add.extend(target_provider);
                    remove.extend(source_provider);
                }
            }
        }
        _ => return Ok(None),
    }
    if add.is_empty() && remove.is_empty() {
        return Ok(None);
    }
    Ok(Some(LabelChange {
        gm_msgid,
        add,
        remove,
    }))
}

/// What one turn of the queue does with due actions.
pub(super) enum Step {
    /// One action, the way [`super::apply_action`] carries it out.
    Single(repo::actions::PendingAction),
    /// Actions that all change the same labels, with their Gmail message
    /// ids, for one messages.batchModify.
    Batch {
        items: Vec<(repo::actions::PendingAction, String)>,
        add: Vec<String>,
        remove: Vec<String>,
    },
}

/// Groups `items`, due actions with the change a batch would make for
/// each, into steps in their order. Neighbours that change the same labels
/// share a batch of at most `max_batch`; a batch of one is a single step.
pub(super) fn group_steps(
    items: Vec<(repo::actions::PendingAction, Option<LabelChange>)>,
    max_batch: usize,
) -> Vec<Step> {
    type Open = (
        Vec<(repo::actions::PendingAction, String)>,
        Vec<String>,
        Vec<String>,
    );
    fn close(open: &mut Option<Open>, steps: &mut Vec<Step>) {
        if let Some((mut items, add, remove)) = open.take() {
            steps.push(if items.len() == 1 {
                Step::Single(items.remove(0).0)
            } else {
                Step::Batch { items, add, remove }
            });
        }
    }
    let mut steps = Vec::new();
    let mut open: Option<Open> = None;
    for (action, change) in items {
        let Some(change) = change else {
            close(&mut open, &mut steps);
            steps.push(Step::Single(action));
            continue;
        };
        let joins = open.as_ref().is_some_and(|(items, add, remove)| {
            items.len() < max_batch && *add == change.add && *remove == change.remove
        });
        if !joins {
            close(&mut open, &mut steps);
            open = Some((Vec::new(), change.add, change.remove));
        }
        if let Some((items, _, _)) = open.as_mut() {
            items.push((action, change.gm_msgid));
        }
    }
    close(&mut open, &mut steps);
    steps
}

/// Sends a batch's label changes to Gmail and settles its actions by the
/// answer (see [`finish_batch`]).
pub(super) async fn execute_batch(
    api: &GmailApi,
    items: Vec<(repo::actions::PendingAction, String)>,
    add: Vec<String>,
    remove: Vec<String>,
) -> Result<()> {
    let (actions, ids): (Vec<_>, Vec<_>) = items.into_iter().unzip();
    let result = api.batch_modify(&ids, &add, &remove).await;
    finish_batch(&api.ctx, &actions, result).await
}

/// Settles a batch's claimed `actions` by Gmail's answer, `result`, as
/// [`super::execute_claimed`] settles one action. A batch Gmail took is
/// done. One Gmail asked to wait for waits as a whole, without spending a
/// try, and the turn stops. One that needs a sign-in waits a minute. Any
/// other failure may be one message's, so each action goes back to the
/// queue marked `noBatch`, to go alone and fail, or not, on its own.
pub(super) async fn finish_batch(
    ctx: &SyncCtx,
    actions: &[repo::actions::PendingAction],
    result: Result<()>,
) -> Result<()> {
    match result {
        Ok(()) => {
            for action in actions {
                let action_id = action.id;
                ctx.db
                    .write(move |conn| repo::actions::set_state(conn, action_id, "done", None))
                    .await?;
                ctx.bus.emit(CoreEvent::ActionState {
                    action_id,
                    state: "done".into(),
                    error: None,
                });
            }
            Ok(())
        }
        Err(error @ CoreError::RateLimited { .. }) => {
            for action in actions {
                crate::queue::defer_limited(ctx, action.id, &error).await?;
            }
            Err(error)
        }
        Err(error @ (CoreError::NeedsReauth | CoreError::Auth(_))) => {
            let message = error.to_string();
            let ids: Vec<i64> = actions.iter().map(|action| action.id).collect();
            ctx.db
                .write(move |conn| {
                    for id in ids {
                        repo::actions::bump_attempt(conn, id, now_ms() + 60_000, &message)?;
                    }
                    Ok(())
                })
                .await?;
            Err(CoreError::NeedsReauth)
        }
        Err(error) => {
            let message = error.to_string();
            let alone: Vec<(i64, Value)> = actions
                .iter()
                .map(|action| {
                    let mut payload = action.payload.clone();
                    payload["noBatch"] = Value::Bool(true);
                    (action.id, payload)
                })
                .collect();
            ctx.db
                .write(move |conn| {
                    for (id, payload) in alone {
                        repo::actions::set_payload(conn, id, &payload)?;
                        repo::actions::set_state(conn, id, "pending", Some(&message))?;
                    }
                    Ok(())
                })
                .await?;
            Ok(())
        }
    }
}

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
