# Backup kèm mật khẩu và đăng nhập — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Backup account trong Settings → Storage có thể mang theo mật khẩu và đăng nhập Gmail/Outlook, khoá bằng passphrase, để nhập trên máy tính khác là chạy ngay.

**Architecture:** Core có ba phần mới: mã hoá bằng passphrase (`accounts/sealed_backup.rs`), lấy bí mật để xuất và cài bí mật khi nhập (`accounts/portable_secrets.rs`, phương thức trên `Core`). App nối chúng vào nút Export và luồng Import có sẵn, thêm một hộp thoại passphrase. Bí mật chỉ đi qua `accounts::credentials`.

**Tech Stack:** Rust 2024, Slint, tokio; thêm `argon2` (RustCrypto), dùng trực tiếp `chacha20poly1305`, `zeroize`, `base64`, `rand` (đã có trong lockfile).

**Spec:** `docs/superpowers/specs/2026-12-20-backup-with-sign-ins-design.md`

## Global Constraints

- Nhánh `dev-jk`, chỉ commit, không push. Commit trailer: `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Cargo: luôn `CARGO_BUILD_JOBS=12` (không sửa `.cargo/config.toml`). Không chạy cả bộ `cargo test -p flectar-mail-core`; chạy test của module đã sửa + clippy. Bỏ qua 2 test bridge vốn lỗi trên Windows (`agents_cannot_attach_the_files_of_flectar_mail`, `bad_lists_of_files_leave_the_draft_as_it_was`) và xoá thư mục `archive-*` chúng để lại.
- Bí mật không bao giờ vào SQLite, log, thông báo lỗi, hay đĩa ở dạng rõ; passphrase không được lưu.
- Backup thường (không tick) xuất ra **byte-for-byte cùng cấu trúc** như hôm nay; backup cũ vẫn nhập được.
- Xuất chỉ **đọc** kho bí mật, không bao giờ ghi.
- KDF mặc định: Argon2id `memoryKiB = 65536`, `iterations = 3`, `parallelism = 1`; salt 16 byte; XChaCha20-Poly1305 nonce 24 byte; khoá 32 byte.
- Passphrase tối thiểu **12 ký tự** (đếm `chars()`), nhập hai lần phải khớp.
- Tên file có bí mật: `flectar-mail-backup-YYYY-MM-DD-sign-ins.json`; backup thường giữ `flectar-mail-backup-YYYY-MM-DD.json`.
- Mỗi chuỗi `UiMessage` mới phải có dòng tương ứng trong bảng khoá ở `ui/app.slint` (cạnh dòng `"Backup exported. Passwords and OAuth tokens were not included."`), chữ tiếng Anh như phần còn lại của app.
- Argon2 và mọi I/O kho bí mật chạy **ngoài** luồng giao diện (`spawn_blocking` / runtime), không `block_on` trên luồng UI cho phần mới.

**Hai điểm kế hoạch khác bản thiết kế (Ruling, báo người dùng khi giao kế hoạch):**
1. **Không thử `access_token` qua mạng khi nhập.** Cài bundle → `tokens.invalidate` → `resume_account`. Nếu nhà cung cấp từ chối token, lần sync đầu tiên tự đưa account về `needs_reauth` như mọi đăng nhập hỏng. Lý do: token endpoint của Google/Microsoft là cố định (`oauth/providers.rs`), không test được không cần mạng; cũng bỏ được chờ mạng theo từng account khi nhập. Cái giá: màn hình kết quả có thể đếm "đã đăng nhập" cho một account mà vài giây sau cần đăng nhập lại.
2. **Bản mobile gặp file có bí mật thì restore luôn không kèm đăng nhập** (không hiện hộp passphrase), màn hình kết quả nói đăng nhập không được khôi phục.

## Review Focus

1. Account chỉ còn slot OAuth kiểu cũ (`RefreshToken`, không có `OAuthBundle`) → không xuất đăng nhập, xuất không ghi gì vào keyring máy A. → test ở Task 2.
2. Email trên máy B viết khác (hoa/thường, dấu chấm Gmail) → vẫn ghép đúng account (`mailbox_key`). → test ở Task 3.
3. File có bí mật cho một email không có trên máy B → bỏ qua, không lỗi. → test ở Task 3.
4. File bị sửa `kdfParams` thành rất lớn → từ chối **trước** khi chạy Argon2. → test ở Task 1.
5. Kho bí mật lỗi khi ghi (keyring khoá) → account đó giữ `needs_reauth`, các account khác vẫn được cài, không panic. → test ở Task 3.

---

### Task 0: Baseline

- [ ] **Step 1:** `CARGO_BUILD_JOBS=12 cargo test -p flectar-mail-core accounts::` → ghi số pass vào ledger.
- [ ] **Step 2:** `CARGO_BUILD_JOBS=12 cargo test -p flectar-mail --lib data_controller::` → ghi số pass.

---

### Task 1: Mã hoá bằng passphrase

**Files:**
- Create: `crates/flectar-mail-core/src/accounts/sealed_backup.rs` (+ `#[cfg(test)] mod tests` trong file)
- Modify: `crates/flectar-mail-core/src/accounts/mod.rs` (`pub mod sealed_backup;`)
- Modify: `crates/flectar-mail-core/Cargo.toml` (thêm `argon2`, `chacha20poly1305`, `zeroize` làm dependency trực tiếp; `base64`, `rand` nếu chưa có)

**Interfaces:**
- Produces:
  ```rust
  #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
  #[serde(rename_all = "camelCase")]
  pub struct KdfParams { pub memory_kib: u32, pub iterations: u32, pub parallelism: u32 }
  impl KdfParams { pub const DEFAULT: Self; }            // 65536, 3, 1
  #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
  #[serde(rename_all = "camelCase")]
  pub struct SealedSecrets { pub kdf: String, pub kdf_params: KdfParams, pub salt: String,
                             pub cipher: String, pub nonce: String, pub ciphertext: String } // base64 STANDARD
  #[derive(Debug, PartialEq, Eq)]
  pub enum SealError { WrongPassphrase, Unsupported, Damaged }
  pub const MIN_PASSPHRASE_CHARS: usize = 12;
  pub fn seal(plaintext: &[u8], passphrase: &str, context: &[u8]) -> Result<SealedSecrets, SealError>;
  pub fn seal_with(plaintext: &[u8], passphrase: &str, context: &[u8], params: KdfParams) -> Result<SealedSecrets, SealError>;
  pub fn open(sealed: &SealedSecrets, passphrase: &str, context: &[u8]) -> Result<zeroize::Zeroizing<Vec<u8>>, SealError>;
  ```
  `kdf = "argon2id"`, `cipher = "xchacha20poly1305"`. AAD = `context` + mọi trường không bí mật (`kdf`, các số của `kdfParams`, `salt`, `cipher`), ghép có dấu phân cách rõ ràng. `open`: `kdf`/`cipher` lạ → `Unsupported`; params ngoài giới hạn (`memory_kib` > 262144, `iterations` > 10, `parallelism` > 4, hoặc bất kỳ = 0) → `Unsupported` **trước khi** chạy KDF; base64 hỏng / salt ≠ 16 byte / nonce ≠ 24 byte → `Damaged`; AEAD thất bại → `WrongPassphrase` (sai passphrase và file bị sửa không phân biệt được — chấp nhận). Khoá dẫn xuất nằm trong `Zeroizing`.

- [ ] **Step 1: Viết test (dùng `seal_with` với params nhỏ `{memory_kib: 64, iterations: 1, parallelism: 1}` để test nhanh trong debug)**
  - `a_sealed_backup_opens_with_its_passphrase` — `open(seal_with(b"secret", "correct horse battery", b"ctx", small)) == b"secret"`.
  - `a_wrong_passphrase_opens_nothing` → `Err(WrongPassphrase)`.
  - `changing_any_sealed_field_breaks_it` — sửa lần lượt 1 byte của `ciphertext`, `nonce`, `salt`, đổi `kdf_params.iterations` (vẫn trong giới hạn), đổi `context` → mỗi lần `Err(WrongPassphrase)` hoặc `Err(Damaged)`, không bao giờ `Ok`.
  - `huge_kdf_params_are_refused_before_deriving` — `memory_kib = 4_194_304` → `Err(Unsupported)`, và test chạy xong < 1 s.
  - `an_unknown_cipher_is_unsupported` — `cipher = "aes"` → `Err(Unsupported)`.
  - `two_seals_differ` — cùng input hai lần → `salt` và `nonce` khác nhau.
  - `the_default_params_are_owasp_argon2id` — `KdfParams::DEFAULT == {65536, 3, 1}` và `seal` ghi đúng params đó (một test chạy `seal` thật, chấp nhận chậm vài giây ở debug).
- [ ] **Step 2:** `CARGO_BUILD_JOBS=12 cargo test -p flectar-mail-core accounts::sealed_backup` → FAIL (chưa có module).
- [ ] **Step 3:** Hiện thực theo Interfaces.
- [ ] **Step 4:** chạy lại → PASS 7/7.
- [ ] **Step 5:** Commit `feat(backup): seal secrets with a passphrase`.

---

### Task 2: Lấy bí mật để xuất

**Files:**
- Create: `crates/flectar-mail-core/src/accounts/portable_secrets.rs`, test trong `crates/flectar-mail-core/src/accounts/portable_secrets_tests.rs` (`#[cfg(test)] #[path = ...] mod tests;`)
- Modify: `crates/flectar-mail-core/src/accounts/mod.rs`
- Modify: `crates/flectar-mail-core/src/device_sync/sign_ins.rs` — `kind_for`, `travels`, `Kind` thành `pub(crate)` (chỉ đổi visibility)

**Interfaces:**
- Produces:
  ```rust
  #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
  pub struct PortableSecrets { pub accounts: Vec<AccountSecrets>, pub app: BTreeMap<String, String> }
  #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
  pub struct AccountSecrets { pub email: String, pub secrets: BTreeMap<String, String> }
  impl Drop for PortableSecrets  // zeroize mọi chuỗi bí mật
  impl Core { pub async fn portable_secrets(&self) -> Result<PortableSecrets> }
  ```
  Khoá map = `Slot::key()`: `"password"`, `"oauth_bundle"`, `"smtp_password"`; app: `"ai_api_key"`, `"deepl_key"`, `"libretranslate_key"`. Quy tắc theo spec mục "Bí mật nào được xuất": theo `kind_for(auth_kind, provider)` lấy `Password` hoặc `OAuthBundle` (bundle bị `!travels` → bỏ); luôn thử `SmtpPassword`; bỏ shared mailbox (`AccountConfig::is_shared_mailbox`); slot lỗi/trống → bỏ slot; account không còn slot nào vẫn **không** có mặt trong `accounts`. Chỉ dùng `credentials::load_async`.

- [ ] **Step 1: Viết test** (core với `DevelopmentFileCredentialStore` như `auto_replies_tests.rs::gmail_core`; ghi bí mật trực tiếp bằng `credentials::store_async`)
  - `a_password_account_takes_its_password_and_smtp_password` — account IMAP mật khẩu `p1`, SMTP `s1` → entry `{password: p1, smtp_password: s1}`.
  - `a_gmail_sign_in_goes_as_its_bundle` — account Gmail OAuth có `OAuthBundle` → `{oauth_bundle: ...}`, không có `password`.
  - `a_generic_oauth_sign_in_stays_home` — `Provider::Generic` + `AuthKind::Oauth2` có bundle → không có entry.
  - `a_sign_in_only_in_old_slots_stays_home` — Gmail OAuth chỉ có slot `RefreshToken` → không có entry, và sau khi gọi, slot `OAuthBundle` vẫn trống, `RefreshToken` vẫn nguyên (xuất không ghi).
  - `a_shared_mailbox_has_nothing_of_its_own` — account shared mailbox → không có entry.
  - `empty_slots_are_left_out` — account mật khẩu không có slot nào → không có entry; `app` rỗng.
  - `app_keys_go_along` — `AiApiKey`/`DeeplKey` dưới account 0 → `app` có `ai_api_key`, `deepl_key`, không có `libretranslate_key`.
  - `secrets_serialize_as_the_spec_shows` — `serde_json::to_value` có dạng `{"accounts":[{"email":..,"secrets":{..}}],"app":{..}}`.
- [ ] **Step 2:** `CARGO_BUILD_JOBS=12 cargo test -p flectar-mail-core accounts::portable_secrets` → FAIL.
- [ ] **Step 3:** Hiện thực `Core::portable_secrets`.
- [ ] **Step 4:** PASS 8/8; `cargo test -p flectar-mail-core device_sync::sign_ins` vẫn PASS.
- [ ] **Step 5:** Commit `feat(backup): gather the secrets a backup carries`.

---

### Task 3: Cài bí mật khi nhập

**Files:**
- Modify: `crates/flectar-mail-core/src/accounts/portable_secrets.rs`, `portable_secrets_tests.rs`
- Modify: `crates/flectar-mail-core/src/lib.rs` nếu cần `pub(crate)` cho thứ đang private (không đổi hành vi)

**Interfaces:**
- Consumes: `PortableSecrets`, `AccountSecrets` (Task 2); `kind_for` (Task 2).
- Produces:
  ```rust
  #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
  pub struct SignInReport { pub signed_in: usize, pub needs_sign_in: usize }
  impl Core {
      pub async fn install_portable_secrets(&self, secrets: &PortableSecrets,
          backup_emails: &[String], restore_app_keys: bool) -> Result<SignInReport>;
  }
  ```
  Với mỗi `AccountSecrets`: tìm account trên máy này theo `mailbox_key(email)` (không có → bỏ qua). Account **cần đăng nhập** = `sync_state == "needs_reauth"` hoặc `load_async` slot chính lỗi. Không cần → không đụng. Cần → chỉ cài slot đúng loại của account (`kind_for`) + `smtp_password`; với OAuth thêm `tokens.invalidate(id)`; sau khi cài xong slot chính thành công và account đang `needs_reauth` → `resume_account(id)`. Lỗi ghi một account → account đó giữ nguyên, tiếp account sau (không trả `Err` cho cả hàm). `restore_app_keys` → ghi đè các khoá app có trong `secrets.app`. Báo cáo: đếm trên các account khớp `backup_emails` (theo `mailbox_key`, bỏ trùng) sau khi cài: `needs_reauth` → `needs_sign_in`, còn lại → `signed_in`. Không gọi mạng (Ruling 1).

- [ ] **Step 1: Viết test**
  - `a_restored_password_account_signs_in` — account mới `needs_reauth`, file có `password` → slot được ghi, `sync_state != "needs_reauth"`, report `{1, 0}`.
  - `a_working_account_keeps_its_own_password` — account đang chạy với `old` → vẫn `old`.
  - `an_account_waiting_for_sign_in_takes_it_from_the_file` — account cũ `needs_reauth` có sẵn → nhận `password` từ file.
  - `accounts_match_by_mailbox_not_id` — file `"A.B@gmail.com"`, máy có `"ab@gmail.com"` với id khác → khớp.
  - `secrets_for_unknown_addresses_are_ignored` — email không có trên máy → `Ok`, không ghi gì.
  - `a_gmail_bundle_installs_and_resumes` — Gmail OAuth `needs_reauth` + `oauth_bundle` → slot `OAuthBundle` được ghi, account ra khỏi `needs_reauth` (không có gọi mạng trong test).
  - `only_the_accounts_own_kind_installs` — account mật khẩu nhận file có `oauth_bundle` → không ghi `OAuthBundle`.
  - `app_keys_follow_restored_preferences` — `restore_app_keys = true` ghi đè `ai_api_key` có sẵn; `false` → giữ nguyên.
  - `a_failing_store_leaves_that_account_waiting` — credential store giả (struct test impl `CredentialStore`, `store` trả `Err` cho một account id) → account đó vẫn `needs_reauth`, account kia được cài, report `{1, 1}`, hàm trả `Ok`.
- [ ] **Step 2:** chạy `cargo test -p flectar-mail-core accounts::portable_secrets` → các test mới FAIL.
- [ ] **Step 3:** Hiện thực `install_portable_secrets`.
- [ ] **Step 4:** PASS (8 cũ + 9 mới).
- [ ] **Step 5:** Commit `feat(backup): install a backup's secrets into accounts that need them`.

---

### Task 4: Xuất backup kèm bí mật (app)

**Files:**
- Modify: `src/data_controller.rs` (handler `on_export_account_backup` ~1325-1470, test module cuối file)
- Modify: `ui/dialogs/settings-dialog.slint` (card "Transfer account setup" ~4610-4625), `ui/app.slint` (callback + bảng khoá `UiMessage`)
- Create: `ui/dialogs/backup-passphrase-dialog.slint` — modal theo mẫu `SyncModal`/`RedeemCodeDialog` trong `ui/device-sync.slint`, hai chế độ: `export` (2 ô mật khẩu + dòng cảnh báo) và `import` (1 ô + nút "Restore" và "Restore without sign-ins"); ô nhập dùng `input-type: password`.

**Interfaces:**
- Consumes: `sealed_backup::{seal, SealedSecrets, MIN_PASSPHRASE_CHARS}` (Task 1), `Core::portable_secrets` (Task 2).
- Produces (trong `src/data_controller.rs`, dùng lại ở Task 5):
  ```rust
  pub(crate) const BACKUP_SEAL_CONTEXT: &[u8] = b"flectar-mail-account-backup/2";
  fn backup_file_name(date: chrono::NaiveDate, with_sign_ins: bool) -> String;
  fn backup_document(accounts: Vec<PortableAccountConfig>, preferences: serde_json::Value,
                     created_at: String, credentials: Option<SealedSecrets>) -> serde_json::Value;
  fn passphrase_problem(first: &str, second: &str) -> Option<UiMessage>;
  ```
  `backup_document(.., None)` cho ra **đúng** JSON hôm nay (`includesCredentials: false`, không có khoá `credentials`); `Some` → `includesCredentials: true` + `credentials`. `passphrase_problem`: < 12 ký tự → `"Use at least 12 characters."`; khác nhau → `"The passphrases don't match."`; ổn → `None`.
  Luồng: Slint thêm `in-out property <bool> backup-include-sign-ins` (ô "Include passwords and sign-ins", mặc định false). Export khi tắt: như cũ. Khi bật: mở dialog chế độ `export`; khi xác nhận hợp lệ → trên runtime: `portable_secrets()` → `serde_json::to_vec` → `spawn_blocking(seal(.., BACKUP_SEAL_CONTEXT))` → về UI → `documents::export_bytes` với tên `-sign-ins`. Status khi xong: `UiMessage::detail("Backup exported with passwords and sign-ins for {} accounts.", n)`. Lỗi seal/đọc: `UiMessage::detail("Could not export backup: {}", ..)` không kèm bí mật. Ghi chú trong card (`transfer-note`) đổi thành nói rõ: bình thường mật khẩu ở lại keyring, tick ô để mang theo.

- [ ] **Step 1: Viết test** (module test có sẵn trong `data_controller.rs`)
  - `a_plain_backup_is_what_it_always_was` — `backup_document(accts, prefs, t, None)` có đúng các khoá `format, version, createdAt, includesCredentials(false), accounts, preferences` và **không** có `credentials`.
  - `a_backup_with_sign_ins_says_so` — `Some(sealed)` → `includesCredentials == true`, `credentials.kdf == "argon2id"`.
  - `a_backup_with_sign_ins_is_named_for_it` — `backup_file_name(2026-12-20, true) == "flectar-mail-backup-2026-12-20-sign-ins.json"`, `false` → `"flectar-mail-backup-2026-12-20.json"`.
  - `a_short_passphrase_is_refused` — 11 ký tự → `Some("Use at least 12 characters.")`; 12 ký tự khớp → `None`; tính theo ký tự (12 ký tự tiếng Việt có dấu → `None`).
  - `passphrases_must_match` → `Some("The passphrases don't match.")`.
- [ ] **Step 2:** `CARGO_BUILD_JOBS=12 cargo test -p flectar-mail --lib data_controller::` → test mới FAIL.
- [ ] **Step 3:** Hiện thực các hàm + nối UI theo Interfaces; thêm khoá `UiMessage` mới vào `ui/app.slint`.
- [ ] **Step 4:** test PASS; `CARGO_BUILD_JOBS=12 cargo clippy --lib --tests` sạch (build Slint thành công là kiểm tra cho phần `.slint`).
- [ ] **Step 5:** Commit `feat(backup): export passwords and sign-ins behind a passphrase`.

---

### Task 5: Nhập backup kèm bí mật (app)

**Files:**
- Modify: `src/data_controller.rs` (`restore_account_backup` ~615-760 và nhánh từ chối ở ~636)
- Modify: `src/import_controller.rs` (nhánh `Inspected::Backup` ~963-990)
- Modify: `ui/dialogs/import-dialog.slint` (stage mới `"passphrase"`, dòng kết quả đăng nhập), `ui/dialogs/backup-passphrase-dialog.slint` (chế độ `import`), `ui/app.slint` (khoá `UiMessage`)

**Interfaces:**
- Consumes: `sealed_backup::{open, SealedSecrets, SealError}` (Task 1), `PortableSecrets`, `Core::install_portable_secrets`, `SignInReport` (Task 2-3), `BACKUP_SEAL_CONTEXT` (Task 4).
- Produces:
  ```rust
  fn backup_credentials(backup: &serde_json::Value) -> Result<Option<SealedSecrets>, String>;
  ```
  `includesCredentials` vắng/false → `Ok(None)`; true + có `credentials` hợp lệ → `Ok(Some)`; true mà thiếu/hỏng → `Err("this backup's passwords and sign-ins are damaged")`. Nhánh `"backups containing credentials are not accepted"` bị bỏ.
  Luồng desktop: `Inspected::Backup(bytes)` → parse JSON + `backup_credentials`. `None` → restore như hôm nay. `Some` → `AccountImport.stage = "passphrase"`, mở dialog chế độ `import`.
  - **Restore**: `spawn_blocking(open(.., BACKUP_SEAL_CONTEXT))`. `WrongPassphrase` → dialog hiện `"Wrong passphrase, or the file was changed."`, giữ stage, chưa ghi gì. `Unsupported`/`Damaged` → lỗi `"restore-failed"` với chi tiết không chứa bí mật. Ok → `serde_json::from_slice::<PortableSecrets>` → chạy `restore_account_backup` như cũ → trên runtime `install_portable_secrets(&secrets, &emails, preferences_restored)` → về UI → stage `"done"` với `AccountImport.signed-in` / `needs-sign-in` (property mới) và refresh danh sách account.
  - **Restore without sign-ins**: restore như backup thường, không đọc khối bí mật.
  - `cfg(mobile)`: `Some` → đi thẳng nhánh "without sign-ins", và kết quả hiện `"Passwords and sign-ins weren't restored on this device."` (Ruling 2).
  Màn hình "done": thêm dòng `"{} accounts signed in, {} need you to sign in."` khi có cài bí mật.

- [ ] **Step 1: Viết test**
  - `an_old_backup_has_no_secrets` — JSON không có `includesCredentials` → `Ok(None)`.
  - `a_plain_backup_has_no_secrets` — `false` → `Ok(None)`.
  - `a_backup_with_secrets_gives_them` — `true` + `credentials` hợp lệ → `Ok(Some(..))` bằng đúng giá trị.
  - `a_backup_claiming_secrets_without_them_is_refused` — `true`, không có `credentials` → `Err`.
  - `secrets_sealed_on_export_open_on_import` — `backup_document(.., Some(seal_with(small)))` → `backup_credentials` → `open` cùng passphrase → `PortableSecrets` ban đầu (round-trip qua JSON thật).
- [ ] **Step 2:** `cargo test -p flectar-mail --lib data_controller::` → test mới FAIL.
- [ ] **Step 3:** Hiện thực + nối UI theo Interfaces.
- [ ] **Step 4:** PASS; `cargo test -p flectar-mail --lib import_controller::` PASS; `cargo clippy --lib --tests` sạch.
- [ ] **Step 5:** Commit `feat(backup): restore passwords and sign-ins from a backup`.

---

### Task 6: Tài liệu và kiểm tra cuối

**Files:**
- Modify: `docs/features.md` (mục "Storage and backups", câu "Passwords and OAuth tokens stay in the system keyring, so a restored device asks you to sign in again.")

- [ ] **Step 1:** Sửa đoạn đó: mặc định mật khẩu ở lại keyring; tick "Include passwords and sign-ins" thì backup mang mật khẩu, đăng nhập Gmail/Outlook, mật khẩu SMTP và khoá AI/dịch, khoá bằng passphrase ≥ 12 ký tự; đăng nhập OAuth nhà cung cấp khác không đi theo; điện thoại không cài chúng.
- [ ] **Step 2:** `cargo fmt --all -- --check`; `CARGO_BUILD_JOBS=12 cargo clippy -p flectar-mail-core --all-targets`; `CARGO_BUILD_JOBS=12 cargo clippy --lib --tests`; `cargo test -p flectar-mail-core accounts::` + `device_sync::`; `cargo test -p flectar-mail --lib data_controller:: import_controller::` → tất cả sạch/PASS.
- [ ] **Step 3:** Build `target-fast` (`CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 cargo build --release --target-dir target-fast`; nếu exe bị khoá bởi cầu nối MCP thì đổi tên file cũ trước) để người dùng kiểm tra tay: xuất có tick → mở file thấy `includesCredentials: true` và không có mật khẩu rõ; nhập trên profile/máy khác → Gmail, Outlook chạy ở cả hai bên; nhập sai passphrase → không thêm account.
- [ ] **Step 4:** Commit `docs: backups can carry passwords and sign-ins`.
