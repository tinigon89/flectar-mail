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
            stream.get_mut().write_all(response.as_bytes()).await.unwrap();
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
    store_resources(ctx, config, &[resource], None, false, false, None, Arrivals::None)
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
    assert_eq!(batchable_change(&ctx, &config, &action).await.unwrap(), None);
}

#[tokio::test]
async fn drafts_are_left_alone() {
    let (_dir, ctx, config) = gmail_account().await;
    let message = stored(&ctx, &config, "d1", &["DRAFT"]).await;
    let action = queued(&ctx, "trash", message, json!({"messageOnly": true})).await;
    assert_eq!(batchable_change(&ctx, &config, &action).await.unwrap(), None);
}

#[tokio::test]
async fn a_message_marked_no_batch_is_left_alone() {
    let (_dir, ctx, config) = gmail_account().await;
    let message = stored(&ctx, &config, "m1", &["INBOX"]).await;
    let payload = json!({"messageOnly": true, "noBatch": true});
    let action = queued(&ctx, "trash", message, payload).await;
    assert_eq!(batchable_change(&ctx, &config, &action).await.unwrap(), None);
}

#[tokio::test]
async fn kinds_change_the_labels_apply_action_does() {
    let (_dir, ctx, config) = gmail_account().await;
    let message = stored(&ctx, &config, "m1", &["INBOX", "UNREAD"]).await;
    let cases: &[(&str, Value, Option<(&[&str], &[&str])>)] = &[
        ("mark_read", json!({}), Some((&[], &["UNREAD"]))),
        ("archive", json!({}), Some((&[], &["INBOX"]))),
        ("spam", json!({}), Some((&["SPAM"], &["INBOX", "TRASH"]))),
        ("not_spam", json!({}), Some((&["INBOX"], &["SPAM"]))),
        ("move", json!({"targetFolderId": 3}), Some((&[], &["INBOX"]))),
        ("move", json!({"targetFolderId": 2}), Some((&["SPAM"], &["INBOX"]))),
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
