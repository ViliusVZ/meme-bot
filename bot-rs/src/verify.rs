//! Port of `verify.ts`: Discord signs every interaction (Ed25519), and anything that doesn't
//! verify is rejected.

use ed25519_dalek::{Signature, Verifier, VerifyingKey};

/// The public key or the signature couldn't be read at all (not merely a wrong signature).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureUnreadable {
    pub detail: String,
}

impl std::fmt::Display for SignatureUnreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SignatureUnreadable: {}", self.detail)
    }
}

impl std::error::Error for SignatureUnreadable {}

/// `hex()`: pairs of characters as `parseInt(pair, 16)` reads them (a bad pair is 0, a pair
/// with one good leading digit is that digit; an odd last character is dropped).
fn hex(s: &str) -> Vec<u8> {
    let chars: Vec<char> = s.chars().collect();
    chars
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| match (pair[0].to_digit(16), pair[1].to_digit(16)) {
            (Some(a), Some(b)) => (a * 16 + b) as u8,
            (Some(a), None) => a as u8,
            _ => 0,
        })
        .collect()
}

/// The app's public key (hex), ready to check signatures with.
///
/// # Errors
///
/// The key isn't 32 bytes, or isn't a valid Ed25519 point.
pub fn import_public_key(public_key: &str) -> Result<VerifyingKey, SignatureUnreadable> {
    let bytes = hex(public_key);
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|b: Vec<u8>| SignatureUnreadable { detail: format!("DataError: Invalid keyData ({} bytes)", b.len()) })?;
    VerifyingKey::from_bytes(&bytes).map_err(|e| SignatureUnreadable { detail: format!("DataError: {e}") })
}

/// Does `sig` sign `ts + body` with the key? The key is only read once the signature looks like
/// one (128 hex digits).
///
/// # Errors
///
/// The key couldn't be read.
pub fn verify_signature(
    sig: Option<&str>,
    ts: Option<&str>,
    body: &[u8],
    key: impl FnOnce() -> Result<VerifyingKey, SignatureUnreadable>,
) -> Result<bool, SignatureUnreadable> {
    let (Some(sig), Some(ts)) = (sig, ts) else { return Ok(false) };
    if sig.is_empty() || ts.is_empty() || sig.len() != 128 || !sig.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(false);
    }
    let key = key()?;
    let signature: [u8; 64] = hex(sig).try_into().unwrap_or([0; 64]);
    let mut message = ts.as_bytes().to_vec();
    message.extend_from_slice(body);
    Ok(key.verify(&message, &Signature::from_bytes(&signature)).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn a_signed_body_verifies_and_a_changed_one_does_not() {
        let signing = SigningKey::from_bytes(&[7; 32]);
        let public = hex::encode(signing.verifying_key().to_bytes());
        let sig = hex::encode(signing.sign(b"123{\"type\":1}").to_bytes());
        let key = || import_public_key(&public);
        assert_eq!(verify_signature(Some(&sig), Some("123"), b"{\"type\":1}", key), Ok(true));
        assert_eq!(verify_signature(Some(&sig), Some("124"), b"{\"type\":1}", key), Ok(false));
        assert_eq!(verify_signature(Some("zz"), Some("123"), b"", key), Ok(false));
        assert_eq!(verify_signature(None, Some("123"), b"", key), Ok(false));
        assert!(verify_signature(Some(&sig), Some("1"), b"", || import_public_key("00")).is_err());
    }

    #[test]
    fn hex_reads_pairs_as_parse_int_does() {
        assert_eq!(hex("0aff1z zz1"), vec![0x0a, 0xff, 1, 0, 0]);
    }
}
