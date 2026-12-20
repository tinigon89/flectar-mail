# Backup kèm mật khẩu và đăng nhập — thiết kế

Nhánh: `dev-jk` (fork cá nhân, không gửi upstream). Ngày: 2026-12-20.

## Ý định

Người dùng quản lý nhiều hộp thư và muốn dùng cùng bộ account trên **máy tính
khác**, chạy **song song** với máy hiện tại, mà không phải đăng nhập lại từng
account. Flectar Mail Sync làm được việc này nhưng là dịch vụ trả phí chạy trên
server của Flectar; người dùng muốn một đường tự chủ: một file backup mang theo
luôn mật khẩu và đăng nhập, khoá bằng passphrase.

Thành công là: xuất một file trên máy A, nhập trên máy B (cùng bản build của
fork), nhập passphrase, và các account Gmail / Outlook / IMAP chạy ngay trên B
trong khi A vẫn chạy bình thường.

## Mục tiêu

- Trong Settings → Storage, xuất backup account **có thể** kèm mật khẩu và đăng
  nhập, khoá bằng passphrase người dùng đặt. Vẫn là **một file** JSON như
  backup hiện có.
- Nhập file đó qua đường Import hiện có: app hỏi passphrase, khôi phục account,
  tuỳ chỉnh và đăng nhập trong một lần.
- Account dùng được song song trên cả hai máy.

## Không làm (non-goals)

- Điện thoại (Android/iOS). Để sau, là một dự án riêng.
- Server sync riêng, đồng bộ trực tiếp giữa hai máy, đồng bộ liên tục. Đây là
  chép một lần.
- Tương thích với bản Flectar Mail chính thức: bản chính thức vẫn từ chối file
  có `includesCredentials: true`. Chấp nhận.
- Bí mật của những thứ backup không mang theo: kết nối CalDAV
  (`CaldavPassword(id)`, `AccountCaldavPassword`), proxy (`ProxyPassword`), dịch
  vụ lưu file (`LinkServicePassword`), khoá Flectar Mail Sync (`DeviceSync`,
  `SyncTrial`), khoá OAuth app nhập trong Sign-in settings.

## Không được xảy ra (anti-goals)

- Bí mật nằm ở dạng rõ trên đĩa, trong log, trong thông báo lỗi, hoặc trong
  SQLite — kể cả tạm thời.
- Passphrase được lưu ở bất cứ đâu.
- Backup thường (không tick ô) thay đổi so với hôm nay, hoặc backup cũ không
  nhập được nữa.
- Nhập file làm hỏng account đang có trên máy B (ghi đè mật khẩu / đăng nhập
  đang chạy).
- Một đăng nhập OAuth chép sang máy B làm hỏng đăng nhập trên máy A.

## Ràng buộc

- Desktop: Windows là nền chính (máy người dùng), code không được phá macOS /
  Linux. Không có tính năng mới cho mobile; mobile vẫn biên dịch được.
- Bí mật chỉ đi qua `accounts::credentials` (`load_async` / `store_async`);
  không có đường nào khác tới kho bí mật.
- Build: `CARGO_BUILD_JOBS=12`; 2 test bridge vốn lỗi trên Windows được bỏ qua;
  verify bằng test của module đã sửa + clippy, không chạy cả bộ core (xem
  memory `cargo-build-jobs`).
- Chuỗi giao diện mới dùng `UiMessage` / `@tr` theo cách app đang làm (có bảng
  khoá trong `ui/app.slint`).

## Các cách đã cân nhắc

- **A. Gộp vào file backup hiện có** — một file, một lần nhập, dùng lại luồng
  Import. Đổi lại: sửa trong đường restore của upstream
  (`src/data_controller.rs`), dễ xung đột khi lấy bản mới. **Người dùng chọn
  cách này.**
- **B. File đăng nhập riêng** — không đụng backup của upstream nhưng hai file,
  hai bước, và nhập sai thứ tự thì không có gì để gắn vào. Không chọn.
- **C. Dựa vào mã hoá của hệ điều hành (DPAPI…)** — loại: file chỉ mở được trên
  đúng máy tạo ra nó.

## Thiết kế

### Giao diện

- Hàng **Export** của backup account trong Settings → Storage
  (`ui/dialogs/settings-dialog.slint`, nút gọi `export_account_backup`) có thêm
  một ô tick **"Include passwords and sign-ins"**, mặc định **tắt**.
- Tắt: xuất y như hôm nay (`"includesCredentials": false`, không có khối bí
  mật).
- Bật: trước hộp thoại lưu file, app hỏi passphrase hai lần (nhập + nhập lại),
  kèm một dòng cảnh báo: file này mở được mọi hộp thư trong đó; ai có file và
  passphrase là đọc được thư. Passphrase tối thiểu **12 ký tự** *(quyết định
  của mình)*; hai lần nhập phải khớp.
- Tên file khi có bí mật: `flectar-mail-backup-YYYY-MM-DD-sign-ins.json`
  *(quyết định của mình — để phân biệt bằng mắt với backup thường)*.
- Khi nhập (luồng Import hiện có, nhánh `Inspected::Backup` trong
  `src/import_controller.rs`): nếu file có `includesCredentials: true`, app hỏi
  passphrase trước khi khôi phục. Có hai lựa chọn: **Restore** (dùng passphrase)
  và **Restore without sign-ins** (bỏ qua khối bí mật, khôi phục như backup
  thường — account về trạng thái cần đăng nhập như hôm nay). Sai passphrase:
  báo "wrong passphrase" và cho nhập lại; chưa có gì được ghi.
- Màn hình kết quả nhập hiện thêm: bao nhiêu account đã đăng nhập sẵn, bao nhiêu
  vẫn cần đăng nhập.

### Định dạng file

Giữ nguyên `format` và `version` của backup hiện có (`account_backup::FORMAT`,
`VERSION`). Thêm:

```json
{
  "includesCredentials": true,
  "credentials": {
    "kdf": "argon2id",
    "kdfParams": { "memoryKiB": 65536, "iterations": 3, "parallelism": 1 },
    "salt": "<base64, 16 byte ngẫu nhiên>",
    "cipher": "xchacha20poly1305",
    "nonce": "<base64, 24 byte ngẫu nhiên>",
    "ciphertext": "<base64>"
  }
}
```

- Khoá 32 byte = Argon2id(passphrase, salt, tham số trên) *(tham số là quyết
  định của mình: mức OWASP khuyên, ~0,5 s trên máy người dùng)*. Tham số được
  ghi trong file để sau này đổi được mà vẫn đọc được file cũ; khi đọc, từ chối
  tham số ngoài một khoảng an toàn (chống file bị sửa để bắt máy dùng hàng GB
  RAM).
- Mã hoá: XChaCha20-Poly1305. **AAD** gắn các trường không bí mật của khối
  (`kdf`, `kdfParams`, `salt`, `cipher`) và `format`/`version`, để sửa chúng là
  giải mã thất bại.
- Bản rõ (chỉ tồn tại trong RAM) là JSON:

```json
{
  "accounts": [
    { "email": "a@gmail.com", "secrets": { "oauth_bundle": "..." } },
    { "email": "b@example.com", "secrets": { "password": "...", "smtp_password": "..." } }
  ],
  "app": { "ai_api_key": "...", "deepl_key": "...", "libretranslate_key": "..." }
}
```

  Khoá trong `secrets` / `app` là `Slot::key()`. Account được nhận diện bằng
  email (đúng khoá mà backup hiện có dùng để ghép profile và màu).

- Thư viện: `chacha20poly1305` (đã có trong `Cargo.lock`, thêm làm dependency
  trực tiếp của `flectar-mail-core`) và **`argon2`** của RustCrypto (dependency
  mới duy nhất). Số ngẫu nhiên lấy từ `rand` / OS RNG như phần còn lại của core.
  Bộ đệm chứa passphrase, khoá và bản rõ được xoá sau khi dùng (`zeroize`, đã
  có trong lockfile) *(quyết định của mình)*.
- Code mã hoá/giải mã đặt trong core (`crates/flectar-mail-core/src/accounts/`,
  cạnh `backup.rs`), có hàm thuần để test: `seal(plaintext, passphrase) ->
  Sealed` và `open(sealed, passphrase) -> Result<plaintext>`.

### Bí mật nào được xuất

Đăng nhập chính của account theo quy tắc Flectar Mail Sync dùng cho
"Passwords and sign-ins" (`device_sync/sign_ins.rs`: `kind_for`, `travels`) —
Sync chỉ chuyển `Password` và `OAuthBundle`, và quy tắc đó đã tính tới việc
dùng song song. Ngoài ra thêm mật khẩu SMTP riêng và khoá cấp app:

| Slot | Xuất khi |
|---|---|
| `Password` | account dùng mật khẩu (`AuthKind::Password`) |
| `OAuthBundle` | account OAuth **Gmail hoặc Microsoft** (`kind_for`), và token không phải loại do nền tảng giữ (`travels` / `is_platform_managed`) |
| `SmtpPassword` | slot có giá trị (SMTP đăng nhập bằng tên riêng) — *quyết định của mình: SMTP là một phần của account, mật khẩu không bị server huỷ khi dùng hai nơi* |
| `AiApiKey`, `DeeplKey`, `LibreTranslateKey` (account id 0) | slot có giá trị — đi cùng cấu hình `ai` / `translation` mà backup vốn đã mang |

- **Không xuất** đăng nhập OAuth của nhà cung cấp khác (`Provider::Generic`,
  ví dụ Fastmail, Stalwart): họ huỷ cả phiên khi một refresh token được dùng ở
  hai nơi, sẽ làm hỏng máy A.
- **Không xuất `CarddavPassword`** *(quyết định của mình)*: backup không mang
  kết nối CardDAV (bảng `carddav_config`, không có trong
  `PortableAccountConfig`), nên mật khẩu sang B không có chỗ dùng. Mang cả kết
  nối CardDAV là phần việc riêng, sửa thêm code upstream — để sau nếu cần.
- **Hộp thư dùng chung Microsoft 365** (shared mailbox) không có đăng nhập
  riêng: không xuất gì cho chúng (như Sync, `sign_ins.rs:363-372`). Trên B
  chúng tự chạy khi account Outlook chủ được đánh thức
  (`resume_account` → `wake_shared_mailboxes`) và được đếm là "đã đăng nhập"
  khi account chủ đã đăng nhập.
- `OAuthBundle` mang theo cả Client ID/secret đã cấp nó, nên máy B refresh được
  kể cả khi bản build ở B có khoá khác.
- **Chỉ đọc slot `OAuthBundle`** *(quyết định của mình)*. Account còn nằm ở các
  slot OAuth cũ (`RefreshToken`, `OAuthClientId`, …) chưa chuyển sang bundle
  thì không xuất đăng nhập và được đếm là "cần đăng nhập". Lý do: hàm chuyển đổi
  `TokenProvider::oauth_credentials` (`oauth/tokens.rs:511-583`) ghi vào keyring
  của máy A và tự điền Client ID của bản build hiện tại — xuất backup không được
  có tác dụng phụ như vậy. App tự chuyển các slot cũ sang bundle ở lần refresh
  token kế tiếp, nên trường hợp này hiếm.
- Xuất **chỉ đọc**, không bao giờ ghi vào kho bí mật của máy A.
- Slot không đọc được (trống, keyring khoá) thì bỏ qua slot đó; xuất vẫn tiếp
  tục. Màn hình xuất báo bao nhiêu account có đăng nhập đi kèm.

### Khi nhập

1. Đọc và giải mã khối bí mật **trước** khi đụng vào database. Sai passphrase /
   file bị sửa → dừng, không ghi gì.
2. Chạy restore như hôm nay (`import_account_configs` …). Account mới được thêm
   ở trạng thái `needs_reauth` như hiện nay.
3. Với mỗi account trong file (ghép theo email bằng `mailbox_key` như restore
   đang làm), cài bí mật khi account trên B **đang cần đăng nhập**: vừa được
   restore thêm vào, hoặc đã có từ trước nhưng ở `needs_reauth` hay chưa có bí
   mật của loại đó *(quyết định của mình — giống điều kiện cài của Sync,
   `sign_ins.rs:576-581`; để nhập lại file sau một lần "Restore without
   sign-ins", sau một backup thường, hay sau một restore hỏng giữa chừng vẫn có
   tác dụng)*. Cài = ghi từng bí mật qua `credentials::store_async`, rồi đưa
   account ra khỏi `needs_reauth` bằng đúng đường Sync dùng khi nhận một đăng
   nhập (`tokens.invalidate`, thử `access_token` với OAuth, `resume_account`).
   - Đăng nhập OAuth bị nhà cung cấp từ chối: xoá bí mật vừa ghi, account giữ
     `needs_reauth`.
   - Không kiểm tra được (offline): giữ lại, account tự thử lại như bình
     thường.
4. **Account trên B đang chạy bình thường (có bí mật, không `needs_reauth`):
   không đụng vào** — không ghi đè mật khẩu hay đăng nhập đang chạy.
5. Bí mật cấp app (`AiApiKey`, `DeeplKey`, `LibreTranslateKey`): ghi khi file
   có chúng **và** restore có khôi phục tuỳ chỉnh *(quyết định của mình)*.
   Restore vốn thay cấu hình `ai` / `translation` của B bằng của A
   (`restore_preferences`), nên khoá phải đi theo cấu hình, nếu không sẽ ghép
   server AI của A với khoá của B và hỏng.
6. Kết quả: số account đã đăng nhập sẵn / số vẫn cần đăng nhập.

### Luồng chạy và chỗ đặt code

- Argon2 (~0,5 s) và việc thử `access_token` qua mạng **không chạy trên luồng
  giao diện**. Restore hiện chạy bằng `runtime.block_on` trên luồng UI
  (`import_controller.rs:968`, `data_controller.rs:667-734`); phần mới chạy
  trên runtime và báo kết quả về giao diện, cửa sổ không bị treo.
- Core có thêm một hàm công khai cho việc "lấy bí mật để xuất" và "cài bí mật
  cho account theo email, kiểm tra, đánh thức account", vì `resume_account`,
  `kind_for`, `travels` và kho bí mật đều là nội bộ của core. Bí mật vẫn chỉ đi
  qua `accounts::credentials`.

### Điện thoại

Luồng restore là code dùng chung với Android/iOS. Bản mobile (`cfg(mobile)`)
**không cài bí mật**: gặp file có bí mật thì chỉ cho "Restore without
sign-ins" *(quyết định của mình — đăng nhập Google từ máy tính cố ý không sang
điện thoại, và phần điện thoại là dự án sau)*.

Nhánh từ chối hiện có ở `restore_account_backup`
(`"backups containing credentials are not accepted"`) được thay bằng luồng
trên; file thiếu khối `credentials` dù `includesCredentials: true` vẫn bị từ
chối.

## Kiểm thử chính

- `seal` → `open` đúng passphrase cho lại đúng bản rõ; sai passphrase, sửa
  ciphertext, sửa salt/params/nonce → lỗi; tham số KDF quá lớn → từ chối trước
  khi chạy KDF.
- Bộ chọn slot: account Gmail/Microsoft OAuth xuất `oauth_bundle`; account
  OAuth Generic không xuất gì; account mật khẩu xuất `password` (+
  `smtp_password` nếu có); slot trống bị bỏ qua.
- Nhập: account mới nhận bí mật theo email (id mới khác id cũ), ra khỏi
  `needs_reauth`; account có sẵn giữ nguyên bí mật cũ; sai passphrase không thêm
  account nào; "Restore without sign-ins" cho kết quả như backup thường.
- Backup thường (không tick) và backup cũ vẫn xuất/nhập như trước.
- Kiểm tra tay trên máy người dùng: xuất trên Windows, nhập trên một profile /
  máy khác chạy bản fork, xác nhận Gmail và Outlook chạy ở cả hai bên.

## Để builder quyết

Bố cục chính xác của hộp thoại passphrase trong Slint, tên hàm/struct, chia
file, cách nối callback Slint ↔ Rust, nội dung chữ cảnh báo (ngắn, rõ, tiếng
Anh như phần còn lại của app).
