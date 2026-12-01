//! floccus's encrypted bookmark file (WV-0055), interoperating exactly.
//!
//! floccus (`src/lib/Crypto.ts`, `adapters/WebDav.ts`) derives an AES-256-GCM key with
//! PBKDF2-HMAC-SHA-256, 250,000 iterations, from the UTF-8 passphrase and the UTF-8 bytes of
//! a salt *string*; encrypts the file's UTF-8 text with a random 16-byte IV and a 128-bit
//! tag, no associated data; and writes base64(IV || ciphertext || tag). The file it writes
//! is the JSON object `{"ciphertext":"...","salt":"..."}` whose salt is 64 random bytes in
//! lower-case hexadecimal. Older versions wrote the base64 alone, salted with the bookmark
//! file's name (`bookmarks.xbel`), which floccus still reads, and so does this.

use aes_gcm::aead::generic_array::typenum::U16;
use aes_gcm::aead::generic_array::GenericArray;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::aes::Aes256;
use aes_gcm::AesGcm;
use base64::Engine as _;
use ring::rand::SecureRandom as _;

/// floccus's PBKDF2 iterations.
pub(crate) const ITERATIONS: u32 = 250_000;
const IV_LEN: usize = 16;
const TAG_LEN: usize = 16;

type Cipher = AesGcm<Aes256, U16>;

fn key(passphrase: &str, salt: &str) -> Cipher {
    let mut key = [0u8; 32];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA256,
        std::num::NonZeroU32::new(ITERATIONS).expect("not zero"),
        salt.as_bytes(),
        passphrase.as_bytes(),
        &mut key,
    );
    Cipher::new(GenericArray::from_slice(&key))
}

fn random(n: usize) -> Result<Vec<u8>, String> {
    let mut bytes = vec![0u8; n];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "the system's random generator failed".to_owned())?;
    Ok(bytes)
}

/// base64 as js-base64 reads it: the standard or the URL alphabet, padding optional,
/// white space ignored.
fn from_base64(text: &str) -> Option<Vec<u8>> {
    let clean: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            c => c,
        })
        .collect();
    base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(clean.trim_end_matches('='))
        .ok()
}

/// floccus's `encryptAES` with a given IV (tests) or a random one.
pub(crate) fn encrypt_with(
    passphrase: &str,
    message: &str,
    salt: &str,
    iv: &[u8; IV_LEN],
) -> String {
    let sealed = key(passphrase, salt)
        .encrypt(GenericArray::from_slice(iv), message.as_bytes())
        .expect("AES-GCM encrypts any message of this size");
    let mut all = iv.to_vec();
    all.extend_from_slice(&sealed);
    base64::engine::general_purpose::STANDARD.encode(all)
}

/// floccus's `decryptAES`: `None` if the payload is not one or the passphrase is wrong.
pub(crate) fn decrypt(passphrase: &str, payload: &str, salt: &str) -> Option<String> {
    let bytes = from_base64(payload)?;
    if bytes.len() < IV_LEN + TAG_LEN {
        return None;
    }
    let (iv, sealed) = bytes.split_at(IV_LEN);
    let plain = key(passphrase, salt)
        .decrypt(GenericArray::from_slice(iv), sealed)
        .ok()?;
    String::from_utf8(plain).ok()
}

/// The file floccus writes for `xbel` under `passphrase`: fresh salt and IV.
pub(crate) fn seal_file(passphrase: &str, xbel: &str) -> Result<String, String> {
    let salt: String = random(64)?.iter().map(|b| format!("{b:02x}")).collect();
    let iv: [u8; IV_LEN] = random(IV_LEN)?.try_into().expect("16 bytes");
    let ciphertext = encrypt_with(passphrase, xbel, &salt, &iv);
    Ok(serde_json::json!({ "ciphertext": ciphertext, "salt": salt }).to_string())
}

/// What a file's body is, read as floccus reads it with `passphrase`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Opened {
    /// Decrypted, or not encrypted (floccus reads a plain file too and encrypts it when it
    /// next writes).
    Text { text: String, encrypted: bool },
    /// Encrypted, and the passphrase does not open it.
    WrongPassphrase,
    /// Neither XBEL nor anything encrypted.
    Unreadable,
}

/// Whether `body` looks encrypted (either of floccus's forms), so that a sync with no
/// passphrase can say so.
pub(crate) fn looks_encrypted(body: &str) -> bool {
    let body = body.trim();
    if body.starts_with('{') {
        return serde_json::from_str::<serde_json::Value>(body)
            .is_ok_and(|json| json.get("ciphertext").is_some());
    }
    !body.contains('<') && from_base64(body).is_some_and(|b| b.len() >= IV_LEN + TAG_LEN)
}

/// Open `body` with `passphrase`; `file_name` is the legacy salt.
pub(crate) fn open_file(passphrase: &str, body: &str, file_name: &str) -> Opened {
    let json = serde_json::from_str::<serde_json::Value>(body.trim()).ok();
    let decrypted = match json.as_ref().and_then(|json| {
        Some((
            json.get("ciphertext")?.as_str()?,
            json.get("salt")?.as_str()?,
        ))
    }) {
        Some((ciphertext, salt)) => decrypt(passphrase, ciphertext, salt),
        None => decrypt(passphrase, body.trim(), file_name),
    };
    match decrypted {
        Some(text) => Opened::Text {
            text,
            encrypted: true,
        },
        None if body.contains(super::xbel::XML_DECLARATION) => Opened::Text {
            text: body.to_owned(),
            encrypted: false,
        },
        None if looks_encrypted(body) => Opened::WrongPassphrase,
        None => Opened::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made with WebCrypto in node 24 (`crypto.subtle`, as floccus calls it): PBKDF2
    /// SHA-256 250000 over the passphrase and the salt string, AES-GCM with this IV.
    const PASS: &str = "pass phrase \u{fc}";
    const MESSAGE: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<xbel version=\"1.0\">\n<bookmark href=\"https://example.org/\" id=\"1\">\n  <title>Ex \u{e4}mple</title>\n</bookmark>\n</xbel>";
    const WEBCRYPTO_FILE: &str = r#"{"ciphertext":"AQgPFh0kKzI5QEdOVVxjavIeEK2raVSdLf1sRuiN77KzeS+trbIt8qVym7+4ADTRXqdNppwEObnRIZoRapK9kIjpYKjy8ziXM272ln9iWy+2EQUE7sbVp0jjmWTr82meeWnwqb0c9bLZZ6XDRBNCrQI9ptUVk7J6tlF17KLrtR6kCeQzdVLbeMcgQLwljC+00ax3pk8BNK5O/ILLdepMKb6sYcDkNzGL0CUG7zQiDSIMwEyMqxxYkw==","salt":"05121f2c394653606d7a8794a1aebbc8d5e2effc091623303d4a5764717e8b98a5b2bfccd9e6f3000d1a2734414e5b6875828f9ca9b6c3d0ddeaf704111e2b38"}"#;
    const WEBCRYPTO_LEGACY: &str = "AQgPFh0kKzI5QEdOVVxjav1ArDkRqsCUYianFk/55H8KoCU1fe0z/4NyIyDU9LAn/m3NDdMAy++qR2JW68wgNSvi5HFvRiYdStaNzQEOWaHhn0ntUy0qznaKDVlZpuP4+D2m8qUO7X+jsp+4FpwD+PpxJw4zGZnXdhKlOWJG0OId/bzrtAqwypS1/+9Z9WhRgufqcdtQYSdlu5NuBiazLcTqJ6YPPkRlPzo/0DxWN7BapONS7L/tlw==";

    fn iv() -> [u8; 16] {
        std::array::from_fn(|i| (i * 7 + 1) as u8)
    }

    // spec: packages/bookmark#R23
    #[test]
    fn webcryptos_files_open_and_the_same_inputs_seal_alike() {
        let opened = open_file(PASS, WEBCRYPTO_FILE, "bookmarks.xbel");
        assert_eq!(
            opened,
            Opened::Text {
                text: MESSAGE.to_owned(),
                encrypted: true
            }
        );
        let json: serde_json::Value = serde_json::from_str(WEBCRYPTO_FILE).unwrap();
        let salt = json["salt"].as_str().unwrap();
        assert_eq!(
            encrypt_with(PASS, MESSAGE, salt, &iv()),
            json["ciphertext"].as_str().unwrap()
        );
        // The legacy form: the base64 alone, salted with the file's name.
        assert_eq!(
            encrypt_with(PASS, MESSAGE, "bookmarks.xbel", &iv()),
            WEBCRYPTO_LEGACY
        );
        assert!(matches!(
            open_file(PASS, WEBCRYPTO_LEGACY, "bookmarks.xbel"),
            Opened::Text {
                encrypted: true,
                ..
            }
        ));
    }

    // spec: packages/bookmark#R23
    #[test]
    fn a_sealed_file_round_trips_and_wrong_or_missing_passphrases_are_told() {
        let sealed = seal_file("secret", MESSAGE).unwrap();
        let json: serde_json::Value = serde_json::from_str(&sealed).unwrap();
        assert_eq!(json["salt"].as_str().unwrap().len(), 128);
        assert!(sealed.starts_with("{\"ciphertext\":"), "{sealed}");
        assert_eq!(
            open_file("secret", &sealed, "bookmarks.xbel"),
            Opened::Text {
                text: MESSAGE.to_owned(),
                encrypted: true
            }
        );
        assert_eq!(
            open_file("wrong", &sealed, "bookmarks.xbel"),
            Opened::WrongPassphrase
        );
        assert!(looks_encrypted(&sealed));
        assert!(looks_encrypted(WEBCRYPTO_LEGACY));
        assert!(!looks_encrypted(MESSAGE));
        assert_eq!(
            open_file("secret", MESSAGE, "bookmarks.xbel"),
            Opened::Text {
                text: MESSAGE.to_owned(),
                encrypted: false
            }
        );
        assert_eq!(
            open_file("secret", "<html>no</html>", "bookmarks.xbel"),
            Opened::Unreadable
        );
    }
}
