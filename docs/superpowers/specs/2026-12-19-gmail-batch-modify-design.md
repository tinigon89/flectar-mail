# Gom thao tác Gmail bằng batchModify, giới hạn agent theo từng account

Ngày: 2026-12-19 · Nhánh: `dev-jk` (fork `tinigon89/flectar-mail`, upstream `flectar/mail`)

## Mục đích

Agent (qua MCP) dọn mail quảng cáo hàng loạt trên nhiều hộp thư: chuyển vào
Trash, Archive, chuyển folder/label. Hiện tại có hai chỗ làm chậm:

1. Mỗi thư Gmail là một request riêng (`messages/{id}/trash` hoặc `/modify`).
2. Agent bị chặn 100 thư/phút, **chung cho mọi account**.

## Mục tiêu

- Hàng đợi Gmail gom các action liên tiếp trên từng thư, cùng một kiểu đổi
  label, thành **một** `POST messages/batchModify`, tối đa 1000 id mỗi lệnh.
- Giới hạn agent tính **theo từng account**:
  - Gmail: 1000 thư/phút.
  - Provider khác (IMAP, JMAP, Outlook/Graph, Exchange, POP3, mail trên máy): 100 thư/phút.
- Mỗi lần gọi `move_messages`, `mark_messages` hay `label_messages` nhận tối
  đa 500 thư (trước là 100).

## Không làm

- Không đổi IMAP, JMAP, Graph hay các provider khác.
- Không thêm ô cài đặt cho giới hạn. Giới hạn là hằng số trong code.
- Không đổi cấu trúc bảng `pending_actions`. Mỗi thư vẫn là một action.

## Điều cấm (dù chạy được vẫn tính là hỏng)

- Mất Undo, mất hàng đợi offline, hoặc mất thử lại khi Google báo 429.
- Đảo thứ tự thao tác trên cùng một thư, ví dụ Trash rồi Undo bị đảo thành
  Undo rồi Trash.
- Action trên cả cuộc hội thoại (thread) bị đổi thành chỉ thay đổi một số thư.
- Xóa vĩnh viễn bất cứ thứ gì.

## Ràng buộc

Đã xác nhận trong tài liệu Gmail API:
- `batchModify` nhận tối đa 1000 id, tốn 50 units mỗi lệnh.
- `TRASH`, `SPAM`, `INBOX`, `UNREAD`, `STARRED` đều thêm hoặc bỏ thủ công được.
- App xin scope `https://mail.google.com/`, đủ quyền gọi `batchModify`.

Chưa xác nhận: thêm label `TRASH` qua `batchModify` có hoàn toàn giống
`messages.trash` hay không. Phải thử trên một account Gmail thật trước khi dùng
hằng ngày.

Giữ phần sửa nhỏ và tách riêng để dễ rebase lên upstream. Hai file
`sync/gmail.rs` (khoảng 9.000 dòng) và `src/agents/server.rs` thay đổi thường xuyên.

## Các cách đã cân nhắc

1. **Gom trong hàng đợi Gmail.** Đã chọn. Giữ được Undo, offline, thử lại và thứ
   tự thao tác. Thao tác bấm tay trên từng thư trong giao diện cũng nhanh lên.
2. **Đường riêng cho agent**, gọi `batchModify` không qua hàng đợi. Loại: mất
   Undo, offline và thử lại, database trên máy lệch với Gmail.
3. **Gộp nhiều id vào một action** ngay lúc xếp hàng. Loại: phải đổi cấu trúc
   hàng đợi và cách Undo theo từng thư, đụng nhiều code upstream.

## Thiết kế

### Hàng đợi Gmail (`crates/flectar-mail-core/src/sync/gmail.rs`)

- **Tách hàm tính label.** Tách phần tính `add`/`remove` trong `apply_action`
  thành một hàm dùng chung. Hàm này trả về "đổi label trên một thư" khi action
  gom được, ngược lại trả về "không gom được".
- **Điều kiện để gom được:** action trên một thư (`messageOnly`, không dùng
  `threads/...`), không phải draft, và thuộc một trong các loại:
  - `mark_read`, `mark_unread`, `star`, `unstar`
  - `archive`, `unarchive`, `spam`, `not_spam`
  - `add_label`, `remove_label`
  - `move` không đi ra từ Trash của draft
  - `trash`, gom thành `addLabelIds: ["TRASH"]`
- **`execute_actions`:**
  - Lấy nhiều action đến hạn hơn, tối đa khoảng 1000, thay vì 20.
  - Duyệt theo đúng thứ tự `created_at, id`. Gom các action **liên tiếp** có
    cùng cặp `(add, remove)` thành một nhóm, tối đa 1000.
  - Gặp action khác kiểu thì đóng nhóm, gửi đi, rồi chạy action đó như cũ.
  - Action không gom được vẫn đi đường cũ, tối đa 20 cái mỗi lượt như trước
    (gồm cả send và upload draft).
- **Nhóm chỉ có một action** thì chạy như cũ, gọi `messages.trash` hoặc `modify`.
- **Xử lý kết quả của một nhóm:**
  - Thành công: mọi action trong nhóm chuyển sang `done`.
  - Google báo giới hạn (`RateLimited`): hoãn mọi action trong nhóm bằng
    `defer_limited`, rồi dừng lượt như hiện nay.
  - Lỗi đăng nhập: xử lý như cách hiện tại cho từng action.
  - Lỗi khác: chạy lại từng action theo đường cũ, để lỗi rơi đúng vào thư gây
    ra nó.

### Agent (`src/agents/server.rs`)

- `RateLimiter.changes` đếm riêng cho từng `account_id`, trong cửa sổ trượt 60 giây.
- Hạn mức của account lấy theo `ScopeAccount.protocol`:
  `MailProtocol::Gmail` được 1000, provider khác được 100.
- `limit_changes` nhận danh sách thư, đếm số thư của từng account, và từ chối
  cả lệnh nếu bất kỳ account nào vượt hạn mức. Thông báo lỗi nêu hạn mức của
  account đó.
- `MAX_CHANGED_MESSAGES` đổi từ 100 thành 500.
- `CALLS_PER_MINUTE` giữ nguyên 120.
- Sửa câu "100 messages a minute" trong `docs/features.md` và mọi chỗ khác nhắc
  đến mức cũ.

### Kiểm thử

- Test Gmail dùng HTTP server giả có sẵn trong `gmail.rs`. Cần các trường hợp:
  - Nhiều action Trash trên từng thư tạo đúng một `batchModify` với đủ id.
  - Nhóm bị ngắt khi gặp action khác kiểu, và thứ tự được giữ.
  - Action trên thread và action trên draft không bị gom.
  - Lỗi 429 hoãn cả nhóm.
  - Lỗi 400 chạy lại từng action.
- Test agent:
  - Hai account đếm riêng.
  - Gmail cho qua 1000 thư, IMAP chặn ở 101 thư.
  - Lệnh có 501 id bị từ chối.

## Để người làm tự quyết

- Tên hàm và kiểu dữ liệu.
- Con số chính xác khi lấy action đến hạn, khoảng 1000.
- Cách gắn nhóm vào luồng `execute_uploads` và `extra_sends` hiện có.
