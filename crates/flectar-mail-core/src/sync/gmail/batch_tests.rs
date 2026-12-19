//! Queued label changes going to a stand-in Gmail as batchModify requests.
use super::*;
use crate::sync::gmail::tests::gmail_account;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const OK_EMPTY: &str = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

/// Requests a stand-in Gmail took, as its request line and body.
type Taken = Arc<Mutex<Vec<(String, String)>>>;

/// A stand-in Gmail that answers one connection with each of `responses`
/// in turn, keeping what each request asked.
async fn fake_gmail(responses: Vec<String>) -> (String, Taken) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let taken: Taken = Arc::default();
    let kept = Arc::clone(&taken);
    tokio::spawn(async move {
        for response in responses {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut request_line = String::new();
            stream.read_line(&mut request_line).await.unwrap();
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            stream.read_exact(&mut body).await.unwrap();
            kept.lock().unwrap().push((
                request_line.trim().to_owned(),
                String::from_utf8(body).unwrap(),
            ));
            stream
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        }
    });
    (origin, taken)
}

/// A Gmail account signed in, so requests carry a token.
pub(super) async fn signed_in_account() -> (tempfile::TempDir, SyncCtx, AccountConfig) {
    let (dir, ctx, config) = gmail_account().await;
    ctx.tokens
        .store_initial(
            config.id,
            "access".into(),
            Some(3600),
            Some("refresh".into()),
            "client".into(),
            None,
        )
        .await
        .unwrap();
    (dir, ctx, config)
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[tokio::test]
async fn many_messages_change_labels_in_one_request() {
    let (_dir, ctx, config) = signed_in_account().await;
    let (origin, taken) = fake_gmail(vec![OK_EMPTY.to_owned()]).await;
    let api = GmailApi::new(ctx, config).unwrap().with_batch_base(&origin);
    api.batch_modify(&strings(&["a", "b", "c"]), &strings(&["TRASH"]), &[])
        .await
        .unwrap();
    let taken = taken.lock().unwrap().clone();
    assert_eq!(taken.len(), 1);
    assert!(
        taken[0]
            .0
            .starts_with("POST /gmail/v1/users/me/messages/batchModify"),
        "{}",
        taken[0].0
    );
    let body: Value = serde_json::from_str(&taken[0].1).unwrap();
    assert_eq!(
        body,
        json!({"ids": ["a", "b", "c"], "addLabelIds": ["TRASH"], "removeLabelIds": []})
    );
}

#[tokio::test]
async fn a_batch_gmail_slows_down_is_rate_limited() {
    let (_dir, ctx, config) = signed_in_account().await;
    let body = r#"{"error":{"message":"slow down","errors":[{"reason":"rateLimitExceeded"}]}}"#;
    let response = format!(
        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 30\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let (origin, _taken) = fake_gmail(vec![response]).await;
    let api = GmailApi::new(ctx, config).unwrap().with_batch_base(&origin);
    let result = api
        .batch_modify(&strings(&["a"]), &[], &strings(&["INBOX"]))
        .await;
    match result {
        Err(CoreError::RateLimited { retry_after, .. }) => {
            assert_eq!(retry_after, Some(Duration::from_secs(30)));
        }
        other => panic!("expected RateLimited, got {other:?}"),
    }
}

/// Stores Gmail's message `gm` with `labels`, in a conversation of its
/// own, and gives its local message and conversation ids.
async fn stored(ctx: &SyncCtx, config: &AccountConfig, gm: &str, labels: &[&str]) -> (i64, i64) {
    let resource = json!({
        "id": gm, "threadId": format!("thread-{gm}"),
        "labelIds": labels, "internalDate": now_ms().to_string(),
        "sizeEstimate": 100, "snippet": "Sale",
        "payload": {"headers": [
            {"name": "From", "value": "Shop <ads@shop.test>"},
            {"name": "To", "value": "me@test.dev"},
            {"name": "Subject", "value": "Sale"},
            {"name": "Message-ID", "value": format!("<{gm}@shop.test>")},
        ]}
    });
    store_resources(
        ctx,
        config,
        &[resource],
        None,
        false,
        false,
        None,
        Arrivals::None,
    )
    .await
    .unwrap();
    let gm = gm.to_owned();
    ctx.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT id, thread_id FROM messages WHERE gm_msgid = ?1",
                [&gm],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap()
}

/// Queues an action of `kind` on `message`, as `(message_id, thread_id)`.
async fn queued(
    ctx: &SyncCtx,
    kind: &str,
    message: (i64, i64),
    payload: Value,
) -> repo::actions::PendingAction {
    let kind = kind.to_owned();
    ctx.db
        .write(move |conn| {
            let id = repo::actions::enqueue(
                conn,
                1,
                &kind,
                Some(message.0),
                Some(message.1),
                &payload,
                None,
            )?;
            Ok(repo::actions::get(conn, id)?.unwrap())
        })
        .await
        .unwrap()
}

fn change(gm: &str, add: &[&str], remove: &[&str]) -> LabelChange {
    LabelChange {
        gm_msgid: gm.to_owned(),
        add: strings(add),
        remove: strings(remove),
    }
}

#[tokio::test]
async fn one_messages_trash_becomes_the_trash_label() {
    let (_dir, ctx, config) = gmail_account().await;
    let message = stored(&ctx, &config, "m1", &["INBOX"]).await;
    let action = queued(&ctx, "trash", message, json!({"messageOnly": true})).await;
    assert_eq!(
        batchable_change(&ctx, &config, &action).await.unwrap(),
        Some(change("m1", &["TRASH"], &[]))
    );
}

#[tokio::test]
async fn a_conversations_trash_is_left_alone() {
    let (_dir, ctx, config) = gmail_account().await;
    let message = stored(&ctx, &config, "m1", &["INBOX"]).await;
    let action = queued(&ctx, "trash", message, json!({})).await;
    assert_eq!(
        batchable_change(&ctx, &config, &action).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn drafts_are_left_alone() {
    let (_dir, ctx, config) = gmail_account().await;
    let message = stored(&ctx, &config, "d1", &["DRAFT"]).await;
    let action = queued(&ctx, "trash", message, json!({"messageOnly": true})).await;
    assert_eq!(
        batchable_change(&ctx, &config, &action).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_message_marked_no_batch_is_left_alone() {
    let (_dir, ctx, config) = gmail_account().await;
    let message = stored(&ctx, &config, "m1", &["INBOX"]).await;
    let payload = json!({"messageOnly": true, "noBatch": true});
    let action = queued(&ctx, "trash", message, payload).await;
    assert_eq!(
        batchable_change(&ctx, &config, &action).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn kinds_change_the_labels_apply_action_does() {
    let (_dir, ctx, config) = gmail_account().await;
    let message = stored(&ctx, &config, "m1", &["INBOX", "UNREAD"]).await;
    /// A kind, its payload, and the labels it adds and takes off.
    type Case<'a> = (&'a str, Value, Option<(&'a [&'a str], &'a [&'a str])>);
    let cases: &[Case] = &[
        ("mark_read", json!({}), Some((&[], &["UNREAD"]))),
        ("archive", json!({}), Some((&[], &["INBOX"]))),
        ("spam", json!({}), Some((&["SPAM"], &["INBOX", "TRASH"]))),
        ("not_spam", json!({}), Some((&["INBOX"], &["SPAM"]))),
        (
            "move",
            json!({"targetFolderId": 3}),
            Some((&[], &["INBOX"])),
        ),
        (
            "move",
            json!({"targetFolderId": 2}),
            Some((&["SPAM"], &["INBOX"])),
        ),
        ("send", json!({"draftId": 9}), None),
    ];
    for (kind, payload, expected) in cases {
        let mut payload = payload.clone();
        payload["messageOnly"] = json!(true);
        let action = queued(&ctx, kind, message, payload.clone()).await;
        let expected = expected.map(|(add, remove)| change("m1", add, remove));
        assert_eq!(
            batchable_change(&ctx, &config, &action).await.unwrap(),
            expected,
            "{kind} {payload}"
        );
    }
}

/// A queued action with id `id`, for grouping alone.
fn action(id: i64) -> repo::actions::PendingAction {
    repo::actions::PendingAction {
        id,
        account_id: 1,
        kind: "trash".into(),
        message_id: Some(id),
        thread_id: Some(id),
        payload: json!({"messageOnly": true}),
        state: "pending".into(),
        attempts: 0,
        not_before: None,
        created_at: id,
    }
}

fn trash(id: i64) -> (repo::actions::PendingAction, Option<LabelChange>) {
    (action(id), Some(change(&format!("m{id}"), &["TRASH"], &[])))
}

fn archive(id: i64) -> (repo::actions::PendingAction, Option<LabelChange>) {
    (action(id), Some(change(&format!("m{id}"), &[], &["INBOX"])))
}

/// The ids of each step's actions, in order.
fn shape(steps: &[Step]) -> Vec<Vec<i64>> {
    steps
        .iter()
        .map(|step| match step {
            Step::Single(action) => vec![action.id],
            Step::Batch { items, .. } => items.iter().map(|(action, _)| action.id).collect(),
        })
        .collect()
}

#[test]
fn consecutive_same_changes_form_one_batch() {
    let steps = group_steps(vec![trash(1), trash(2), trash(3)], ACTION_BATCH_SIZE);
    assert_eq!(shape(&steps), vec![vec![1, 2, 3]]);
    let Step::Batch { items, add, remove } = &steps[0] else {
        panic!("expected a batch");
    };
    assert_eq!(add, &strings(&["TRASH"]));
    assert!(remove.is_empty());
    let ids: Vec<&str> = items.iter().map(|(_, gm)| gm.as_str()).collect();
    assert_eq!(ids, ["m1", "m2", "m3"]);
}

#[test]
fn a_different_change_breaks_the_batch_in_order() {
    let steps = group_steps(
        vec![trash(1), trash(2), archive(3), trash(4)],
        ACTION_BATCH_SIZE,
    );
    assert_eq!(shape(&steps), vec![vec![1, 2], vec![3], vec![4]]);
}

#[test]
fn an_undo_after_a_trash_runs_after_it() {
    // The user trashes m1, takes it back to the Inbox, then trashes m3.
    let undo = (action(2), Some(change("m1", &["INBOX"], &[])));
    let steps = group_steps(vec![trash(1), undo, trash(3)], ACTION_BATCH_SIZE);
    assert_eq!(shape(&steps), vec![vec![1], vec![2], vec![3]]);
    assert!(matches!(&steps[1], Step::Single(action) if action.id == 2));
}

#[test]
fn actions_without_a_change_keep_their_place() {
    let steps = group_steps(
        vec![trash(1), (action(2), None), trash(3)],
        ACTION_BATCH_SIZE,
    );
    assert_eq!(shape(&steps), vec![vec![1], vec![2], vec![3]]);
    assert!(steps.iter().all(|step| matches!(step, Step::Single(_))));
}

#[test]
fn batches_stop_at_their_size() {
    let steps = group_steps((1..=5).map(trash).collect(), 2);
    assert_eq!(shape(&steps), vec![vec![1, 2], vec![3, 4], vec![5]]);
}

/// Three trash actions taken from the queue, as a batch's are.
async fn claimed_three(ctx: &SyncCtx) -> Vec<repo::actions::PendingAction> {
    ctx.db
        .write(|conn| {
            let mut actions = Vec::new();
            for _ in 0..3 {
                let id = repo::actions::enqueue(
                    conn,
                    1,
                    "trash",
                    None,
                    None,
                    &json!({"messageOnly": true}),
                    None,
                )?;
                assert!(repo::actions::try_claim(conn, id)?);
                actions.push(repo::actions::get(conn, id)?.unwrap());
            }
            Ok(actions)
        })
        .await
        .unwrap()
}

/// Each action's state, attempts, not_before and payload, as stored now.
async fn stored_actions(
    ctx: &SyncCtx,
    actions: &[repo::actions::PendingAction],
) -> Vec<repo::actions::PendingAction> {
    let ids: Vec<i64> = actions.iter().map(|action| action.id).collect();
    ctx.db
        .read(move |conn| {
            ids.iter()
                .map(|id| Ok(repo::actions::get(conn, *id)?.unwrap()))
                .collect()
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_batch_gmail_took_is_done() {
    let (_dir, ctx, _config) = gmail_account().await;
    let actions = claimed_three(&ctx).await;
    assert!(finish_batch(&ctx, &actions, Ok(())).await.unwrap());
    for action in stored_actions(&ctx, &actions).await {
        assert_eq!(action.state, "done");
    }
}

#[tokio::test]
async fn a_batch_gmail_slowed_waits_without_spending_a_try() {
    let (_dir, ctx, _config) = gmail_account().await;
    let actions = claimed_three(&ctx).await;
    let before = now_ms();
    let result = finish_batch(
        &ctx,
        &actions,
        Err(CoreError::RateLimited {
            service: "Gmail".into(),
            kind: LimitKind::Requests,
            retry_after: Some(Duration::from_secs(30)),
            detail: "slow down".into(),
        }),
    )
    .await;
    assert!(matches!(result, Err(CoreError::RateLimited { .. })));
    for action in stored_actions(&ctx, &actions).await {
        assert_eq!(action.state, "pending");
        assert_eq!(action.attempts, 0);
        assert!(action.not_before.unwrap() >= before + 29_000);
    }
}

#[tokio::test]
async fn a_rejected_batch_goes_one_by_one() {
    let (_dir, ctx, _config) = gmail_account().await;
    let actions = claimed_three(&ctx).await;
    let go_on = finish_batch(
        &ctx,
        &actions,
        Err(CoreError::Other("Gmail 400 Bad Request: Invalid id".into())),
    )
    .await
    .unwrap();
    assert!(!go_on, "the turn ends, so nothing queued later goes first");
    for action in stored_actions(&ctx, &actions).await {
        assert_eq!(action.state, "pending");
        assert_eq!(action.payload["noBatch"], true);
        assert_eq!(action.payload["messageOnly"], true);
    }
    // Not tried alone yet, so whoever waits for them still waits.
    let ids: Vec<i64> = actions.iter().map(|action| action.id).collect();
    let errors: Vec<Option<String>> = ctx
        .db
        .read(move |conn| {
            ids.iter()
                .map(|id| {
                    Ok(conn.query_row(
                        "SELECT last_error FROM pending_actions WHERE id = ?1",
                        [id],
                        |row| row.get(0),
                    )?)
                })
                .collect()
        })
        .await
        .unwrap();
    assert_eq!(errors, vec![None, None, None]);
}

#[tokio::test]
async fn a_batch_that_needs_sign_in_waits_a_minute() {
    let (_dir, ctx, _config) = gmail_account().await;
    let actions = claimed_three(&ctx).await;
    let before = now_ms();
    let result = finish_batch(&ctx, &actions, Err(CoreError::NeedsReauth)).await;
    assert!(matches!(result, Err(CoreError::NeedsReauth)));
    for action in stored_actions(&ctx, &actions).await {
        assert_eq!(action.state, "pending");
        // Signing in again is the user's to do, not the actions' fault.
        assert_eq!(action.attempts, 0);
        assert!(action.not_before.unwrap() >= before + 59_000);
    }
}

/// Three messages in the Inbox, each with a queued trash of that message
/// alone, as an agent's move to Trash leaves them.
async fn three_trashed(ctx: &SyncCtx, config: &AccountConfig) -> Vec<repo::actions::PendingAction> {
    let mut actions = Vec::new();
    for gm in ["m1", "m2", "m3"] {
        let message = stored(ctx, config, gm, &["INBOX"]).await;
        actions.push(queued(ctx, "trash", message, json!({"messageOnly": true})).await);
    }
    actions
}

#[tokio::test]
async fn queued_trash_goes_to_gmail_in_one_request() {
    let (_dir, ctx, config) = signed_in_account().await;
    let actions = three_trashed(&ctx, &config).await;
    let (origin, taken) = fake_gmail(vec![OK_EMPTY.to_owned()]).await;
    let api = GmailApi::new(ctx.clone(), config)
        .unwrap()
        .with_batch_base(&origin);
    let (_tx, mut rx) = mpsc::channel(1);
    let remaining = execute_actions(&api, &mut rx).await.unwrap();
    assert!(!remaining);
    let taken = taken.lock().unwrap().clone();
    assert_eq!(taken.len(), 1);
    assert!(
        taken[0].0.contains("/messages/batchModify"),
        "{}",
        taken[0].0
    );
    let body: Value = serde_json::from_str(&taken[0].1).unwrap();
    assert_eq!(body["ids"], json!(["m1", "m2", "m3"]));
    assert_eq!(body["addLabelIds"], json!(["TRASH"]));
    for action in stored_actions(&ctx, &actions).await {
        assert_eq!(action.state, "done");
    }
}

#[tokio::test]
async fn a_rejected_batch_is_left_to_go_one_by_one() {
    let (_dir, ctx, config) = signed_in_account().await;
    let actions = three_trashed(&ctx, &config).await;
    let body = r#"{"error":{"message":"Invalid id","errors":[{"reason":"invalidArgument"}]}}"#;
    let response = format!(
        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let (origin, taken) = fake_gmail(vec![response]).await;
    let api = GmailApi::new(ctx.clone(), config)
        .unwrap()
        .with_batch_base(&origin);
    let (_tx, mut rx) = mpsc::channel(1);
    // Not run again: alone, they would go to Gmail itself.
    let remaining = execute_actions(&api, &mut rx).await.unwrap();
    assert!(remaining);
    assert_eq!(taken.lock().unwrap().len(), 1);
    for action in stored_actions(&ctx, &actions).await {
        assert_eq!(action.state, "pending");
        assert_eq!(action.payload["noBatch"], true);
    }
}

#[tokio::test]
async fn a_batch_cut_off_stays_a_batch_and_waits() {
    for error in [
        CoreError::Offline,
        CoreError::Network("Gmail 503 Service Unavailable: try later".into()),
    ] {
        let (_dir, ctx, _config) = gmail_account().await;
        let actions = claimed_three(&ctx).await;
        let before = now_ms();
        let result = finish_batch(&ctx, &actions, Err(error)).await;
        assert!(
            matches!(result, Err(CoreError::Offline | CoreError::Network(_))),
            "{result:?}"
        );
        for action in stored_actions(&ctx, &actions).await {
            assert_eq!(action.state, "pending");
            assert_eq!(action.payload.get("noBatch"), None);
            assert!(action.not_before.unwrap() > before);
        }
    }
}

/// A label of the account, which Gmail doesn't know yet.
async fn new_label(ctx: &SyncCtx) -> i64 {
    ctx.db
        .write(|conn| Ok(repo::labels::save(conn, None, "Deals", "#e0708a", 0, Some(1))?.id))
        .await
        .unwrap()
}

#[tokio::test]
async fn a_label_gmail_does_not_know_yet_is_left_alone() {
    let (_dir, ctx, config) = gmail_account().await;
    let message = stored(&ctx, &config, "m1", &["INBOX"]).await;
    let label_id = new_label(&ctx).await;
    let payload = json!({"labelId": label_id, "messageOnly": true});
    let action = queued(&ctx, "add_label", message, payload).await;
    assert_eq!(
        batchable_change(&ctx, &config, &action).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_label_action_without_its_label_is_left_alone() {
    let (_dir, ctx, config) = gmail_account().await;
    let message = stored(&ctx, &config, "m1", &["INBOX"]).await;
    let action = queued(&ctx, "add_label", message, json!({"messageOnly": true})).await;
    assert_eq!(
        batchable_change(&ctx, &config, &action).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_conversations_label_is_left_alone() {
    let (_dir, ctx, config) = gmail_account().await;
    let message = stored(&ctx, &config, "m1", &["INBOX"]).await;
    ctx.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO gmail_labels (account_id, provider_id, name) VALUES (1, 'Label_9', 'Deals')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let label_id = new_label(&ctx).await;
    let action = queued(&ctx, "add_label", message, json!({"labelId": label_id})).await;
    assert_eq!(
        batchable_change(&ctx, &config, &action).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_rejected_batch_ends_the_turn() {
    let (_dir, ctx, config) = signed_in_account().await;
    let actions = three_trashed(&ctx, &config).await;
    // The user then archives m1's conversation, which goes alone.
    let m1 = (
        actions[0].message_id.unwrap(),
        actions[0].thread_id.unwrap(),
    );
    let later = queued(&ctx, "archive", m1, json!({})).await;
    let body = r#"{"error":{"message":"Invalid id","errors":[{"reason":"invalidArgument"}]}}"#;
    let response = format!(
        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let (origin, _taken) = fake_gmail(vec![response]).await;
    let api = GmailApi::new(ctx.clone(), config)
        .unwrap()
        .with_batch_base(&origin);
    let (_tx, mut rx) = mpsc::channel(1);
    assert!(execute_actions(&api, &mut rx).await.unwrap());
    let later = &stored_actions(&ctx, &[later]).await[0];
    assert_eq!(later.state, "pending");
    assert_eq!(later.attempts, 0);
}

#[tokio::test]
async fn a_turn_sends_at_most_twenty_requests() {
    let (_dir, ctx, config) = signed_in_account().await;
    // Pairs that change different labels from their neighbours: 21 batches.
    let mut actions = Vec::new();
    for pair in 0..21 {
        let kind = if pair % 2 == 0 { "trash" } else { "archive" };
        for half in 0..2 {
            let message = stored(&ctx, &config, &format!("m{pair}-{half}"), &["INBOX"]).await;
            actions.push(queued(&ctx, kind, message, json!({"messageOnly": true})).await);
        }
    }
    let (origin, taken) = fake_gmail(vec![OK_EMPTY.to_owned(); 21]).await;
    let api = GmailApi::new(ctx.clone(), config)
        .unwrap()
        .with_batch_base(&origin);
    let (_tx, mut rx) = mpsc::channel(1);
    assert!(execute_actions(&api, &mut rx).await.unwrap());
    assert_eq!(taken.lock().unwrap().len(), 20);
    for action in stored_actions(&ctx, &actions[40..]).await {
        assert_eq!(action.state, "pending");
    }
}

#[tokio::test]
async fn a_message_twice_in_a_batch_goes_to_gmail_once() {
    let (_dir, ctx, config) = signed_in_account().await;
    let m1 = stored(&ctx, &config, "m1", &["INBOX"]).await;
    let m2 = stored(&ctx, &config, "m2", &["INBOX"]).await;
    let only = json!({"messageOnly": true});
    let actions = vec![
        queued(&ctx, "trash", m1, only.clone()).await,
        queued(&ctx, "trash", m1, only.clone()).await,
        queued(&ctx, "trash", m2, only).await,
    ];
    let (origin, taken) = fake_gmail(vec![OK_EMPTY.to_owned()]).await;
    let api = GmailApi::new(ctx.clone(), config)
        .unwrap()
        .with_batch_base(&origin);
    let (_tx, mut rx) = mpsc::channel(1);
    assert!(!execute_actions(&api, &mut rx).await.unwrap());
    let body: Value = serde_json::from_str(&taken.lock().unwrap()[0].1).unwrap();
    assert_eq!(body["ids"], json!(["m1", "m2"]));
    for action in stored_actions(&ctx, &actions).await {
        assert_eq!(action.state, "done");
    }
}

#[tokio::test]
async fn undoing_a_label_that_went_alone_may_batch_again() {
    let (_dir, ctx, config) = gmail_account().await;
    let message = stored(&ctx, &config, "m1", &["INBOX"]).await;
    let label_id = new_label(&ctx).await;
    let payload = json!({"labelId": label_id, "messageOnly": true, "noBatch": true});
    let action = queued(&ctx, "add_label", message, payload).await;
    let inverse = ctx
        .db
        .write(move |conn| {
            repo::actions::set_state(conn, action.id, "done", None)?;
            crate::revert_action(conn, &action)?;
            Ok(conn.query_row(
                "SELECT payload FROM pending_actions WHERE kind = 'remove_label'",
                [],
                |row| row.get::<_, String>(0),
            )?)
        })
        .await
        .unwrap();
    let inverse: Value = serde_json::from_str(&inverse).unwrap();
    assert_eq!(inverse["messageOnly"], true);
    assert_eq!(inverse.get("noBatch"), None);
}
