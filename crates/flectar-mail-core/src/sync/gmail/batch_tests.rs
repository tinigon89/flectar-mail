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
