# Gom thao tác Gmail bằng batchModify + giới hạn agent theo account: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Hàng đợi Gmail gom các action liên tiếp trên từng thư, cùng một kiểu đổi
label, thành một `messages/batchModify`. Agent được 1000 thư/phút trên mỗi account
Gmail và 100 thư/phút trên mỗi account khác.

**Architecture:**
- Code mới của Gmail nằm trong module con mới `sync/gmail/batch.rs`.
- Module này gồm: tính label của một action, nhóm các action liên tiếp, gửi
  `batchModify`, và xử lý kết quả.
- `gmail.rs` chỉ sửa ba chỗ: thêm một field vào `GmailApi`, khai báo `mod batch;`
  và vòng lặp trong `execute_actions`. Như vậy rebase lên upstream ít xung đột.
- Phía agent đổi `RateLimiter` sang đếm theo từng `account_id`.

**Tech Stack:** Rust (edition 2024, cần rustc ≥ 1.95), tokio, reqwest, rusqlite.

**Spec:** `docs/superpowers/specs/2026-12-19-gmail-batch-modify-design.md`

## Global Constraints

- Nhánh `dev-jk`. Chỉ commit, không push.
- Gmail: `ACTION_BATCH_SIZE = 1000` id mỗi `batchModify`, chi phí `cost::MESSAGES_BATCH_MODIFY` (50).
- Agent: Gmail 1000 thư/phút, provider khác 100 thư/phút, cho mỗi account, cửa sổ trượt 60 giây.
- `MAX_CHANGED_MESSAGES = 500` mỗi lần gọi. `CALLS_PER_MINUTE` giữ nguyên 120.
- Mỗi thư vẫn là một dòng `pending_actions`. Không đổi schema.
- Không gom action trên thread, action trên draft, hoặc action đã có `payload.noBatch == true`.
- Không xóa vĩnh viễn. Thứ tự action trên cùng một thư phải giữ nguyên.
- Comment và chuỗi trong code viết tiếng Anh, theo văn phong upstream.

## Review Focus

1. **Undo ngay sau Trash.** Một thư bị Trash rồi chuyển lại Inbox phải chạy đúng
   thứ tự Trash trước, Inbox sau, không bị gộp hay đảo. Test ở Task 4: `an_undo_after_a_trash_runs_after_it`.
2. **Một id trong nhóm đã bị xóa ở nơi khác,** Gmail trả 400 hoặc 404 cho cả nhóm.
   Mọi action trong nhóm phải quay về `pending` kèm `noBatch` để chạy lại từng thư.
   Không action nào được đánh dấu `done`. Test ở Task 5 và Task 6.
3. **Gmail trả 429 cho nhóm.** Cả nhóm hoãn theo `Retry-After`, không tốn lượt thử
   (`attempts` giữ nguyên). Test ở Task 5.
4. **Một lần gọi của agent có thư từ hai account, một account vượt hạn mức.**
   Không account nào bị trừ, và thông báo lỗi nêu đúng hạn mức của account vượt.
   Test ở Task 1.
5. **Agent gửi 500 thư IMAP trong một lần gọi.** Bị từ chối ngay, thông báo nêu 100
   thư/phút. Test ở Task 1.

---

### Task 0: Toolchain và kiểm tra trạng thái ban đầu

**Files:** không sửa file nào.

- [ ] **Step 1:** Chạy `rustup update stable`. Kiểm tra `rustc --version` ra ≥ 1.95.
- [ ] **Step 2:** Chạy `cargo test -p flectar-mail-core --lib sync::gmail::` để có kết quả mốc. Expected: PASS.
- [ ] **Step 3:** Chạy `cargo test --lib agents::server::` ở thư mục gốc để có kết quả mốc. Expected: PASS.
  - Crate gốc build cả Slint, lần đầu sẽ lâu.
  - Nếu Step 2 hoặc Step 3 fail trên máy Windows trước khi sửa gì, dừng lại và báo cho người dùng.

---

### Task 1: Agent: giới hạn theo từng account, 500 thư mỗi lần gọi

**Files:**
- Modify: `src/agents/server.rs`
  - các hằng số ở dòng 51-55
  - `RateLimiter` ở dòng 122-162
  - `limit_changes` ở dòng 1435-1449
  - ba chỗ gọi `limit_changes` ở dòng 1484, 1579, 1653
  - tests ở dòng 2015-2025
- Modify: `src/agents/tools.rs:411-419` (`message_ids()` schema)
- Modify: `docs/features.md:1574-1579`

**Interfaces:**
- Produces:
  - `pub(crate) const MAX_CHANGED_MESSAGES: usize = 500;`
  - `const GMAIL_CHANGES_PER_MINUTE: usize = 1000;`
  - `const CHANGES_PER_MINUTE: usize = 100;` (đổi nghĩa thành hạn mức của provider khác Gmail)
  - `fn changes_per_minute(protocol: MailProtocol) -> usize`
  - `RateLimiter.changes: HashMap<i64, VecDeque<(Instant, usize)>>`
  - `fn allow_changes(&mut self, now: Instant, wanted: &[(i64, usize, usize)]) -> Result<(), (i64, usize)>`
    - `wanted` gồm các bộ `(account_id, count, per_minute)`.
    - Kiểm tra mọi account trước, rồi mới ghi nhận. Chỉ ghi khi tất cả đều qua.
    - Nếu bị từ chối, `Err` trả về `(account_id, per_minute)` của account vượt đầu tiên.
  - `fn limit_changes(limiter: &Mutex<RateLimiter>, scope: &Scope, messages: &[MessageDetail]) -> Result<(), Failure>`
    - Đếm số thư theo `message.account_id`.
    - Lấy hạn mức từ `scope.account(id).map(|a| a.protocol)`. Nếu không thấy account thì dùng 100.

- [ ] **Step 1: Viết test fail** trong `mod tests` của `server.rs`. Thay test `agents_change_a_limited_number_of_messages_a_minute`, thêm các test mới:

```rust
#[test]
fn agents_change_a_limited_number_of_messages_a_minute() {
    let mut limiter = RateLimiter::default();
    let start = Instant::now();
    assert!(limiter.allow_changes(start, &[(1, 60, 100)]).is_ok());
    assert!(limiter.allow_changes(start, &[(1, 40, 100)]).is_ok());
    assert_eq!(limiter.allow_changes(start + Duration::from_secs(30), &[(1, 1, 100)]), Err((1, 100)));
    assert!(limiter.allow(start + Duration::from_secs(30)));
    assert!(limiter.allow_changes(start + Duration::from_secs(60), &[(1, 100, 100)]).is_ok());
}

#[test]
fn each_account_counts_its_own_changes() {
    let mut limiter = RateLimiter::default();
    let now = Instant::now();
    assert!(limiter.allow_changes(now, &[(1, 100, 100)]).is_ok());
    assert!(limiter.allow_changes(now, &[(2, 1000, 1000)]).is_ok());
    assert_eq!(limiter.allow_changes(now, &[(2, 1, 1000)]), Err((2, 1000)));
}

#[test]
fn a_call_over_one_accounts_limit_changes_nothing() {
    let mut limiter = RateLimiter::default();
    let now = Instant::now();
    assert_eq!(limiter.allow_changes(now, &[(1, 50, 100), (2, 1001, 1000)]), Err((2, 1000)));
    assert!(limiter.allow_changes(now, &[(1, 100, 100)]).is_ok());
}

#[test]
fn gmail_accounts_change_more_a_minute() {
    assert_eq!(changes_per_minute(MailProtocol::Gmail), 1000);
    assert_eq!(changes_per_minute(MailProtocol::Imap), 100);
    assert_eq!(changes_per_minute(MailProtocol::Jmap), 100);
}

#[test]
fn five_hundred_imap_messages_are_refused_at_once() {
    let mut limiter = RateLimiter::default();
    assert_eq!(limiter.allow_changes(Instant::now(), &[(1, 500, 100)]), Err((1, 100)));
}
```

Trong `src/agents/tools.rs`, thêm vào `mod tests` (tạo mới nếu chưa có):

```rust
#[test]
fn message_ids_take_as_many_as_a_call_may_change() {
    assert_eq!(message_ids()["maxItems"], super::super::server::MAX_CHANGED_MESSAGES);
}
```

Nếu đường dẫn module khác thì sửa cho đúng. Yêu cầu là giá trị phải bằng 500.

- [ ] **Step 2: Chạy test để xác nhận fail.** Chạy `cargo test --lib agents::`. Expected: lỗi biên dịch vì sai chữ ký `allow_changes`, thiếu `changes_per_minute`, và `MAX_CHANGED_MESSAGES` chưa phải `pub(crate)`.
- [ ] **Step 3: Implement.** Làm theo các chữ ký ở phần Interfaces, rồi sửa các chỗ liên quan:
  - `limit_changes` trả lỗi bằng chuỗi `format!("Agents can change {per_minute} messages a minute in account {account_id}. Wait a minute, then try again.")`.
  - Ba chỗ gọi đổi thành `limit_changes(limiter, scope, &messages)?`.
  - `message_ids()` dùng `MAX_CHANGED_MESSAGES` thay cho số 100 viết cứng.
  - Sửa comment ở dòng 51-55 cho đúng ý nghĩa mới, tức hạn mức theo từng account.
- [ ] **Step 4: Sửa docs.** Trong `docs/features.md` ở dòng 1578-1579, thay câu "Together they can change 100 messages a minute." bằng:
  "They can change 1,000 messages a minute in each Gmail account and 100 a minute in each other account."
- [ ] **Step 5: Chạy test để xác nhận pass.** Chạy `cargo test --lib agents::`. Expected: PASS, gồm cả các test trong `bridge.rs`.
- [ ] **Step 6: Commit**

```bash
git add src/agents/server.rs src/agents/tools.rs docs/features.md
git commit -m "feat(agents): limit message changes per account, 1000 a minute on Gmail"
```

---

### Task 2: Gmail: module `batch` và `GmailApi::batch_modify`

**Files:**
- Create: `crates/flectar-mail-core/src/sync/gmail/batch.rs`
- Create: `crates/flectar-mail-core/src/sync/gmail/batch_tests.rs`
  - Nạp file này giống cách `idle.rs` nạp `idle_tests.rs`.
- Modify: `crates/flectar-mail-core/src/sync/gmail.rs`
  - Thêm `mod batch;` cạnh `mod idle;` ở dòng 33-34.
  - Thêm field `batch_base: String` vào `struct GmailApi` ở dòng 175-182.
  - Trong `GmailApi::new`, gán `batch_base: GMAIL_API.to_owned()`.

**Interfaces:**
- Produces:
  - `pub(super) const ACTION_BATCH_SIZE: usize = 1000;` trong `batch.rs`.
  - `impl GmailApi { pub(super) async fn batch_modify(&self, ids: &[String], add: &[String], remove: &[String]) -> Result<()> }`
    - Gửi `POST {batch_base}/messages/batchModify` với body `{"ids", "addLabelIds", "removeLabelIds"}`.
    - Chi phí là `cost::MESSAGES_BATCH_MODIFY`.
    - Gọi qua `self.post_json` có sẵn và bỏ qua giá trị trả về.
  - `#[cfg(test)] impl GmailApi { pub(super) fn with_batch_base(mut self, origin: &str) -> Self }`
    - Gán `batch_base = format!("{origin}/gmail/v1/users/me")`.
  - Trong `batch_tests.rs`: helper `async fn fake_gmail(responses: Vec<String>) -> (String, Arc<Mutex<Vec<(String, String)>>>)`.
    - Mỗi lần nhận một kết nối, nó đọc request line, các header và body theo `Content-Length`.
    - Nó ghi lại cặp `(request line, body)` rồi trả lần lượt từng response thô trong danh sách.
    - Cách viết theo mẫu `compressing_server` ở `gmail.rs:8068`.
  - Helper `async fn signed_in_account() -> (TempDir, SyncCtx, AccountConfig)`.
    - Nó gọi `super::tests::gmail_account()`, rồi `ctx.tokens.store_initial(...)` như ở `gmail.rs:8105-8115`.

- [ ] **Step 1: Viết test fail** trong `batch_tests.rs`:
  - `many_messages_change_labels_in_one_request`:
    - Fake server trả `"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"`.
    - Gọi `api.batch_modify(&["a","b","c"], &["TRASH"], &[])`.
    - Assert kết quả `Ok(())` và server nhận đúng một request.
    - Request line bắt đầu bằng `POST /gmail/v1/users/me/messages/batchModify`.
    - Body parse thành JSON bằng `json!({"ids":["a","b","c"],"addLabelIds":["TRASH"],"removeLabelIds":[]})`.
  - `a_batch_gmail_slows_down_is_rate_limited`:
    - Server trả 429, header `Retry-After: 30`, body `{"error":{"message":"slow down","errors":[{"reason":"rateLimitExceeded"}]}}`.
    - Assert kết quả khớp `Err(CoreError::RateLimited { retry_after: Some(d), .. })` với `d == Duration::from_secs(30)`.
- [ ] **Step 2: Chạy test để xác nhận fail.** Chạy `cargo test -p flectar-mail-core --lib sync::gmail::batch`. Expected: lỗi biên dịch vì chưa có `batch_modify` và `with_batch_base`.
- [ ] **Step 3: Implement.** Làm theo các chữ ký ở phần Interfaces.
- [ ] **Step 4: Chạy test để xác nhận pass.** Chạy lại lệnh ở Step 2. Expected: PASS.
- [ ] **Step 5: Commit.** `git add` hai file mới cùng `sync/gmail.rs`, rồi `git commit -m "feat(gmail): batchModify request for queued label changes"`.

---

### Task 3: `batchable_change`: tính label của một action gom được

**Files:**
- Modify: `crates/flectar-mail-core/src/sync/gmail/batch.rs`
- Test: `crates/flectar-mail-core/src/sync/gmail/batch_tests.rs`

**Interfaces:**
- Consumes:
  - `super::conversation_scope(Option<String>, &Value) -> Option<String>` ở `gmail.rs:5404`
  - `super::provider_label_for_action(ctx, config, local_label_id)` ở `gmail.rs` (cùng file với `apply_action`)
  - `roles::*`
- Produces:
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub(super) struct LabelChange { pub gm_msgid: String, pub add: Vec<String>, pub remove: Vec<String> }`
  - `pub(super) async fn batchable_change(ctx: &SyncCtx, config: &AccountConfig, action: &repo::actions::PendingAction) -> Result<Option<LabelChange>>`

Hàm trả `None` trong các trường hợp sau, và chỉ khi đó:
- `payload.noBatch == true`;
- `kind` không nằm trong bảng dưới;
- `message_id` là `None`;
- không tìm thấy `gm_msgid`, hoặc thư là draft. Lấy hai giá trị này bằng cùng câu SQL ở `gmail.rs:5249-5268`;
- `conversation_scope(gm_thrid, &payload)` là `Some`, nghĩa là action áp cho cả thread, trừ `star` và `unstar`;
- `add` và `remove` đều rỗng.

Bảng label phải khớp với `apply_action` ở `gmail.rs:5276-5378`:

| kind | add | remove |
|---|---|---|
| mark_read | | UNREAD |
| mark_unread | UNREAD | |
| star / unstar | STARRED / | / STARRED |
| archive / unarchive | / INBOX | INBOX / |
| trash | TRASH | |
| spam | SPAM | INBOX, TRASH |
| not_spam | INBOX | SPAM |
| add_label / remove_label | label của provider / | / label của provider |
| move, đích role ARCHIVE | | INBOX |
| move, đích role INBOX | INBOX | |
| move, đích role TRASH | TRASH | |
| move, đích role SPAM | SPAM | INBOX |
| move, folder khác | `gmail_labels.provider_id` của đích (nếu có) | `provider_id` của `srcFolderId` (nếu có) |

- [ ] **Step 1: Viết test fail.**
  - Thư dùng trong test được tạo bằng `store_resources` theo mẫu `gmail.rs:7080-7113`, với `threadId` riêng cho mỗi thư.
  - Action được tạo bằng `repo::actions::enqueue(conn, 1, kind, Some(message_id), Some(thread_id), &payload, None)`.

  Các test cần có:
  - `one_messages_trash_becomes_the_trash_label`: payload `{"messageOnly":true}`. Kết quả là `Some(LabelChange{gm_msgid:"m1", add:["TRASH"], remove:[]})`.
  - `a_conversations_trash_is_left_alone`: payload `{}`, thread có `gm_thrid`. Kết quả là `None`.
  - `drafts_are_left_alone`: thư có `labelIds` chứa `"DRAFT"`, payload `{"messageOnly":true}`. Kết quả là `None`.
  - `a_message_marked_no_batch_is_left_alone`: payload `{"messageOnly":true,"noBatch":true}`. Kết quả là `None`.
  - `kinds_change_the_labels_apply_action_does`: một bảng các trường hợp, payload luôn có `messageOnly: true`:
    - `mark_read` → `([], ["UNREAD"])`
    - `archive` → `([], ["INBOX"])`
    - `spam` → `(["SPAM"], ["INBOX","TRASH"])`
    - `not_spam` → `(["INBOX"], ["SPAM"])`
    - `move` với `{"targetFolderId":3}` (Archive) → `([], ["INBOX"])`
    - `move` với `{"targetFolderId":2}` (Spam) → `(["SPAM"], ["INBOX"])`
    - `send` → `None`
- [ ] **Step 2: Chạy test để xác nhận fail.** Chạy `cargo test -p flectar-mail-core --lib sync::gmail::batch`. Expected: lỗi biên dịch.
- [ ] **Step 3: Implement** `batchable_change`. Hàm này là bản tính riêng, không sửa `apply_action`, để giữ `gmail.rs` gần với upstream nhất có thể.
- [ ] **Step 4: Chạy test để xác nhận pass.** Expected: PASS.
- [ ] **Step 5: Commit.** `git commit -m "feat(gmail): find the queued actions a batch can carry"`

---

### Task 4: `group_steps`: nhóm các action liên tiếp

**Files:**
- Modify: `crates/flectar-mail-core/src/sync/gmail/batch.rs`
- Test: `crates/flectar-mail-core/src/sync/gmail/batch_tests.rs`

**Interfaces:**
- Produces:
  - `pub(super) enum Step { Single(PendingAction), Batch { items: Vec<(PendingAction, String)>, add: Vec<String>, remove: Vec<String> } }`
    - Trong `items`, mỗi phần tử là cặp `(action, gm_msgid)`.
  - `pub(super) fn group_steps(items: Vec<(PendingAction, Option<LabelChange>)>, max_batch: usize) -> Vec<Step>`
- Hàm là hàm thuần, không đọc DB và không gọi mạng. Quy tắc:
  - Thứ tự đầu vào được giữ nguyên.
  - Các phần tử liên tiếp có `Some` và cùng cặp `(add, remove)` được gộp chung một nhóm, tối đa `max_batch` phần tử.
  - Phần tử `None` thành `Single`.
  - Nhóm chỉ có một phần tử thành `Single`.

- [ ] **Step 1: Viết test fail.**
  - Dùng helper dựng `PendingAction` giả với các id 1, 2, 3, … và helper `trash(gm)` / `archive(gm)` để tạo `LabelChange`.
  - Kết quả so bằng một hàm rút gọn `shape(&[Step]) -> Vec<Vec<i64>>`, trả về danh sách id của từng step.

  Các test cần có:
  - `consecutive_same_changes_form_one_batch`: ba Trash → `[[1,2,3]]`, và một `Batch` có `add == ["TRASH"]`.
  - `a_different_change_breaks_the_batch_in_order`: Trash, Trash, Archive, Trash → `[[1,2],[3],[4]]`.
  - `an_undo_after_a_trash_runs_after_it`: Trash m1, Unarchive m1 (`add: ["INBOX"]`), Trash m2 → `[[1],[2],[3]]`, với step thứ hai là `Single` của action 2.
  - `actions_without_a_change_keep_their_place`: Trash, `None` (send), Trash → `[[1],[2],[3]]`, cả ba đều là `Single`.
  - `batches_stop_at_their_size`: `max_batch = 2`, năm Trash → `[[1,2],[3,4],[5]]`.
- [ ] **Step 2: Chạy test để xác nhận fail.** Expected: lỗi biên dịch.
- [ ] **Step 3: Implement** `group_steps`.
- [ ] **Step 4: Chạy test để xác nhận pass.** Expected: PASS.
- [ ] **Step 5: Commit.** `git commit -m "feat(gmail): group consecutive queued label changes"`

---

### Task 5: `finish_batch` và `execute_batch`: xử lý kết quả của một nhóm

**Files:**
- Modify: `crates/flectar-mail-core/src/sync/gmail/batch.rs`
- Test: `crates/flectar-mail-core/src/sync/gmail/batch_tests.rs`

**Interfaces:**
- Consumes:
  - `crate::queue::defer_limited(ctx, action_id, &error)`
  - `repo::actions::{set_state, set_payload, bump_attempt}`
  - `CoreEvent::ActionState`
  - `GmailApi::batch_modify` (Task 2)
- Produces:
  - `pub(super) async fn finish_batch(ctx: &SyncCtx, actions: &[PendingAction], result: Result<()>) -> Result<()>`
    - Thành công: mọi action chuyển sang `done` và phát `ActionState { state: "done" }` cho từng action. Trả `Ok(())`.
    - `Err(RateLimited)`: gọi `defer_limited` cho từng action, rồi trả lại chính lỗi đó.
    - `Err(NeedsReauth | Auth(_))`: gọi `bump_attempt(id, now_ms() + 60_000, msg)` cho từng action. Trả `Err(CoreError::NeedsReauth)`.
    - Lỗi khác: với từng action, đặt `payload.noBatch = true` và `set_state("pending", Some(msg))`. Trả `Ok(())`. Lượt sau các action này sẽ chạy riêng từng thư theo đường cũ.
  - `pub(super) async fn execute_batch(api: &GmailApi, items: Vec<(PendingAction, String)>, add: Vec<String>, remove: Vec<String>) -> Result<()>`
    - Gọi `batch_modify` với các `gm_msgid`, rồi chuyển kết quả cho `finish_batch`.

- [ ] **Step 1: Viết test fail.**
  - Tạo ba action bằng `enqueue`, rồi claim bằng `repo::actions::try_claim`.
  - Gọi `finish_batch` với từng loại kết quả.
  - Đọc lại `state`, `attempts`, `not_before`, `payload` từ `pending_actions`.

  Các test cần có:
  - `a_batch_gmail_took_is_done`: kết quả `Ok(())`. Cả ba action có state `done`.
  - `a_batch_gmail_slowed_waits_without_spending_a_try`:
    - Kết quả là `Err(CoreError::RateLimited { service: "Gmail".into(), kind: LimitKind::Requests, retry_after: Some(Duration::from_secs(30)), detail: "slow down".into() })`.
    - Hàm phải trả `Err`.
    - Cả ba action ở `pending`, `attempts == 0`, và `not_before >= now + 29_000`.
  - `a_rejected_batch_goes_one_by_one`:
    - Kết quả là `Err(CoreError::Other("Gmail 400 Bad Request: Invalid id".into()))`.
    - Hàm trả `Ok(())`.
    - Cả ba action ở `pending`, `payload["noBatch"] == true`, và không action nào ở `done`.
  - `a_batch_that_needs_sign_in_waits_a_minute`:
    - Kết quả là `Err(CoreError::NeedsReauth)`.
    - Hàm trả `Err(NeedsReauth)`.
    - Cả ba action ở `pending` với `attempts == 1`.
- [ ] **Step 2: Chạy test để xác nhận fail.** Expected: lỗi biên dịch.
- [ ] **Step 3: Implement** `finish_batch` và `execute_batch`.
- [ ] **Step 4: Chạy test để xác nhận pass.** Expected: PASS.
- [ ] **Step 5: Commit.** `git commit -m "feat(gmail): settle a batch's actions by Gmail's answer"`

---

### Task 6: Nối vào `execute_actions`

**Files:**
- Modify: `crates/flectar-mail-core/src/sync/gmail.rs:5411-5436` (`execute_actions`)
- Test: `crates/flectar-mail-core/src/sync/gmail/batch_tests.rs`

**Interfaces:**
- Consumes: `batchable_change`, `group_steps`, `execute_batch`, `ACTION_BATCH_SIZE`, cùng các hàm `claim_action`, `execute_claimed`, `execute_uploads` có sẵn.
- Produces: `execute_actions` giữ nguyên chữ ký `async fn execute_actions(api: &GmailApi, send_rx: &mut mpsc::Receiver<()>) -> Result<bool>`.

Luồng mới:
1. Đọc `repo::actions::due(conn, account_id, now_ms(), DUE_AT_ONCE)` với `const DUE_AT_ONCE: i64 = 1000;`.
2. Với mỗi action, tính `batchable_change`. Từ đó gọi `group_steps(items, ACTION_BATCH_SIZE)`.
3. Duyệt các step theo thứ tự:
   - `Batch`:
     - Claim từng action bằng `claim_action`. Action nào không claim được thì bỏ qua.
     - Nếu claim được từ 2 action trở lên, gọi `execute_batch(...).await?`.
     - Nếu claim được đúng 1 action, gọi `execute_claimed(api, action).await?`.
   - `Single`:
     - Đi đúng đường cũ, gồm claim, `execute_uploads` hoặc `execute_claimed`, và cơ chế `extra_sends`.
     - Mỗi lượt chạy tối đa `LIMIT = 20` step `Single`. Hết hạn mức thì `break`.
4. Trả về `has_due` như cũ.

- [ ] **Step 1: Viết test fail.**
  - Dùng `signed_in_account()`.
  - Tạo `api` bằng `GmailApi::new(ctx, config)?.with_batch_base(&origin)`.
  - Tạo channel bằng `let (_tx, mut rx) = mpsc::channel(1);`.

  Các test cần có:
  - `queued_trash_goes_to_gmail_in_one_request`:
    - Có ba thư và ba action `trash` với payload `{"messageOnly":true}`.
    - Fake server chỉ có một response 200.
    - Sau khi `execute_actions(&api, &mut rx)`, server nhận đúng một request `batchModify` với ba id theo thứ tự.
    - Cả ba action ở `done`, và hàm trả `Ok(false)`.
  - `a_rejected_batch_is_left_to_go_one_by_one`:
    - Fake server trả `400` với body `{"error":{"message":"Invalid id","errors":[{"reason":"invalidArgument"}]}}`.
    - Hàm trả `Ok(true)`.
    - Cả ba action ở `pending` với `noBatch == true`.
    - Không gọi `execute_actions` lần hai, vì đường riêng từng thư sẽ gửi request tới Gmail thật.
- [ ] **Step 2: Chạy test để xác nhận fail.** Chạy `cargo test -p flectar-mail-core --lib sync::gmail::batch`. Expected: FAIL, vì server không nhận request nào (code cũ đi `messages/{id}/trash` tới `GMAIL_API`), hoặc vì lỗi token hay mạng.
- [ ] **Step 3: Implement.** Viết lại vòng lặp trong `execute_actions` theo luồng trên.
- [ ] **Step 4: Chạy toàn bộ test Gmail.** Chạy `cargo test -p flectar-mail-core --lib sync::`. Expected: PASS, kể cả các test cũ.
- [ ] **Step 5: Commit.** `git commit -m "feat(gmail): send runs of queued label changes as one batchModify"`

---

### Task 7: Kiểm tra cuối

- [ ] **Step 1:** Chạy `cargo fmt --all -- --check`. Expected: không có diff. Nếu có, chạy `cargo fmt --all` rồi commit `style: rustfmt`.
- [ ] **Step 2:** Chạy `cargo clippy -p flectar-mail-core --all-targets -- -D warnings`. Expected: không có warning mới so với kết quả mốc. Sửa các warning do code mới gây ra.
- [ ] **Step 3:** Chạy `cargo test -p flectar-mail-core` và `cargo test --lib agents::`. Expected: PASS.
- [ ] **Step 4:** Ghi lại cho người dùng phần kiểm tra tay trên một account Gmail thật, vì chưa xác minh được việc thêm label `TRASH` có giống `messages.trash` hay không:
  1. Bật quyền Move messages cho agent.
  2. Cho agent Trash 3–5 thư quảng cáo.
  3. Mở Gmail web, kiểm tra thư nằm trong Thùng rác và đã rời Inbox.
  4. Bấm Undo trong Flectar, kiểm tra thư quay lại Inbox.
