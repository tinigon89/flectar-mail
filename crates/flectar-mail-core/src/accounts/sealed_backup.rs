//! Secrets sealed under a passphrase, for a backup that carries passwords
//! and sign-ins to another computer.
//!
//! The passphrase becomes a key through Argon2id; the secrets are sealed with
//! XChaCha20-Poly1305. Every field that says how to open them is bound to
//! the ciphertext, so changing one makes the file unreadable rather than
//! weaker.

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization as _;
use zeroize::Zeroizing;

/// The shortest passphrase a backup takes, in characters.
pub const MIN_PASSPHRASE_CHARS: usize = 12;

/// `passphrase` as the key is made from it: composed (NFC), so accents typed
/// as one character or as a letter with combining marks are the same.
pub fn normalized_passphrase(passphrase: &str) -> Zeroizing<String> {
    Zeroizing::new(passphrase.nfc().collect())
}

const KDF: &str = "argon2id";
const CIPHER: &str = "xchacha20poly1305";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;

/// The bounds a file's KDF settings must keep, so a changed file can't make
/// opening it take gigabytes or minutes.
const MAX_MEMORY_KIB: u32 = 262_144;
const MAX_ITERATIONS: u32 = 10;
const MAX_PARALLELISM: u32 = 4;

/// How hard turning the passphrase into a key is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KdfParams {
    pub memory_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
}

impl KdfParams {
    /// OWASP's first Argon2id choice: 64 MiB, three passes, one lane.
    pub const DEFAULT: Self = Self {
        memory_kib: 65_536,
        iterations: 3,
        parallelism: 1,
    };

    fn in_bounds(self) -> bool {
        (8 * self.parallelism..=MAX_MEMORY_KIB).contains(&self.memory_kib)
            && (1..=MAX_ITERATIONS).contains(&self.iterations)
            && (1..=MAX_PARALLELISM).contains(&self.parallelism)
    }
}

/// Secrets as a backup file carries them; binary fields are base64.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedSecrets {
    pub kdf: String,
    pub kdf_params: KdfParams,
    pub salt: String,
    pub cipher: String,
    pub nonce: String,
    pub ciphertext: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SealError {
    /// The passphrase is wrong, or the sealed secrets were changed: the two
    /// can't be told apart.
    WrongPassphrase,
    /// Sealed in a way this version can't open, or with settings outside
    /// what it accepts.
    Unsupported,
    /// A field isn't what it should be.
    Damaged,
}

/// Seal `plaintext` under `passphrase` with the default KDF settings.
/// `context` names what the secrets belong to; opening needs the same.
pub fn seal(
    plaintext: &[u8],
    passphrase: &str,
    context: &[u8],
) -> Result<SealedSecrets, SealError> {
    seal_with(plaintext, passphrase, context, KdfParams::DEFAULT)
}

/// [`seal`] with chosen KDF settings.
pub fn seal_with(
    plaintext: &[u8],
    passphrase: &str,
    context: &[u8],
    params: KdfParams,
) -> Result<SealedSecrets, SealError> {
    if !params.in_bounds() {
        return Err(SealError::Unsupported);
    }
    let mut salt = [0u8; SALT_LEN];
    let mut nonce = [0u8; NONCE_LEN];
    let mut rng = rand::rng();
    rng.fill_bytes(&mut salt);
    rng.fill_bytes(&mut nonce);
    let key = derive_key(passphrase, &salt, params)?;
    let aad = bound_fields(context, KDF, params, &salt, CIPHER);
    let ciphertext = XChaCha20Poly1305::new((&*key).into())
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| SealError::Unsupported)?;
    Ok(SealedSecrets {
        kdf: KDF.into(),
        kdf_params: params,
        salt: STANDARD.encode(salt),
        cipher: CIPHER.into(),
        nonce: STANDARD.encode(nonce),
        ciphertext: STANDARD.encode(ciphertext),
    })
}

/// Open secrets sealed by [`seal`] with the same passphrase and context.
pub fn open(
    sealed: &SealedSecrets,
    passphrase: &str,
    context: &[u8],
) -> Result<Zeroizing<Vec<u8>>, SealError> {
    if sealed.kdf != KDF || sealed.cipher != CIPHER || !sealed.kdf_params.in_bounds() {
        return Err(SealError::Unsupported);
    }
    let salt: [u8; SALT_LEN] = decode_exact(&sealed.salt)?;
    let nonce: [u8; NONCE_LEN] = decode_exact(&sealed.nonce)?;
    let ciphertext = STANDARD
        .decode(&sealed.ciphertext)
        .map_err(|_| SealError::Damaged)?;
    let key = derive_key(passphrase, &salt, sealed.kdf_params)?;
    let aad = bound_fields(
        context,
        &sealed.kdf,
        sealed.kdf_params,
        &salt,
        &sealed.cipher,
    );
    XChaCha20Poly1305::new((&*key).into())
        .decrypt(
            &XNonce::from(nonce),
            Payload {
                msg: &ciphertext,
                aad: &aad,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| SealError::WrongPassphrase)
}

fn derive_key(
    passphrase: &str,
    salt: &[u8],
    params: KdfParams,
) -> Result<Zeroizing<[u8; 32]>, SealError> {
    let params = Params::new(
        params.memory_kib,
        params.iterations,
        params.parallelism,
        Some(32),
    )
    .map_err(|_| SealError::Unsupported)?;
    let passphrase = normalized_passphrase(passphrase);
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), salt, key.as_mut())
        .map_err(|_| SealError::Unsupported)?;
    Ok(key)
}

/// The fields the ciphertext is bound to, each with its length first.
fn bound_fields(
    context: &[u8],
    kdf: &str,
    params: KdfParams,
    salt: &[u8],
    cipher: &str,
) -> Vec<u8> {
    let mut bound = Vec::new();
    for field in [context, kdf.as_bytes(), salt, cipher.as_bytes()] {
        bound.extend_from_slice(&(field.len() as u32).to_be_bytes());
        bound.extend_from_slice(field);
    }
    for number in [params.memory_kib, params.iterations, params.parallelism] {
        bound.extend_from_slice(&number.to_be_bytes());
    }
    bound
}

fn decode_exact<const N: usize>(field: &str) -> Result<[u8; N], SealError> {
    STANDARD
        .decode(field)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(SealError::Damaged)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cheap enough for debug builds; the real default is far stronger.
    const SMALL: KdfParams = KdfParams {
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    };
    const PASSPHRASE: &str = "correct horse battery";

    fn sealed() -> SealedSecrets {
        seal_with(b"secret", PASSPHRASE, b"ctx", SMALL).unwrap()
    }

    #[test]
    fn a_sealed_backup_opens_with_its_passphrase() {
        let opened = open(&sealed(), PASSPHRASE, b"ctx").unwrap();
        assert_eq!(opened.as_slice(), b"secret");
    }

    #[test]
    fn a_wrong_passphrase_opens_nothing() {
        assert_eq!(
            open(&sealed(), "correct horse battery!", b"ctx").unwrap_err(),
            SealError::WrongPassphrase
        );
    }

    fn flip_first_byte(field: &str) -> String {
        let mut bytes = STANDARD.decode(field).unwrap();
        bytes[0] ^= 1;
        STANDARD.encode(bytes)
    }

    #[test]
    fn changing_any_sealed_field_breaks_it() {
        let original = sealed();
        let mut changed = Vec::new();
        let mut ciphertext = original.clone();
        ciphertext.ciphertext = flip_first_byte(&original.ciphertext);
        changed.push(ciphertext);
        let mut nonce = original.clone();
        nonce.nonce = flip_first_byte(&original.nonce);
        changed.push(nonce);
        let mut salt = original.clone();
        salt.salt = flip_first_byte(&original.salt);
        changed.push(salt);
        let mut params = original.clone();
        params.kdf_params.iterations = 2;
        changed.push(params);
        for sealed in changed {
            assert!(open(&sealed, PASSPHRASE, b"ctx").is_err(), "{sealed:?}");
        }
        assert!(open(&original, PASSPHRASE, b"other").is_err());
    }

    #[test]
    fn huge_kdf_params_are_refused_before_deriving() {
        let mut sealed = sealed();
        sealed.kdf_params.memory_kib = 4_194_304;
        let started = std::time::Instant::now();
        assert_eq!(
            open(&sealed, PASSPHRASE, b"ctx").unwrap_err(),
            SealError::Unsupported
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn an_unknown_cipher_is_unsupported() {
        let mut sealed = sealed();
        sealed.cipher = "aes".into();
        assert_eq!(
            open(&sealed, PASSPHRASE, b"ctx").unwrap_err(),
            SealError::Unsupported
        );
    }

    #[test]
    fn two_seals_differ() {
        let (first, second) = (sealed(), sealed());
        assert_ne!(first.salt, second.salt);
        assert_ne!(first.nonce, second.nonce);
    }

    #[test]
    fn the_default_params_are_owasp_argon2id() {
        assert_eq!(
            KdfParams::DEFAULT,
            KdfParams {
                memory_kib: 65536,
                iterations: 3,
                parallelism: 1
            }
        );
        let sealed = seal(b"secret", PASSPHRASE, b"ctx").unwrap();
        assert_eq!(sealed.kdf, "argon2id");
        assert_eq!(sealed.cipher, "xchacha20poly1305");
        assert_eq!(sealed.kdf_params, KdfParams::DEFAULT);
        assert_eq!(
            open(&sealed, PASSPHRASE, b"ctx").unwrap().as_slice(),
            b"secret"
        );
    }

    #[test]
    fn a_passphrase_opens_however_its_accents_were_typed() {
        // One computer types "ậ" as one character, another as "a" with two
        // combining marks; both are the same passphrase.
        let composed = "m\u{1EAD}t kh\u{1EA9}u d\u{00E0}i";
        let decomposed = "ma\u{0323}\u{0302}t kha\u{0302}\u{0309}u da\u{0300}i";
        assert_ne!(composed, decomposed);

        let sealed = seal_with(b"secret", composed, b"ctx", SMALL).unwrap();

        assert_eq!(
            open(&sealed, decomposed, b"ctx").unwrap().as_slice(),
            b"secret"
        );
    }
}
