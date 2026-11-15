//! Ed25519 signature adapter for metro (v0.2.5).
//!
//! This is the only crate that links a signature library. `metro-core` talks to
//! it through plain byte arrays so the storage / domain layers stay independent
//! of the crypto implementation (`docs/V0.2.5-SIGNING.md` §3).

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand_core::OsRng;

/// Domain separation prefix for commit v2 signatures.
pub const SIGNING_DOMAIN: &[u8] = b"metro-commit-v2\0";
/// Signature algorithm id stored in the commit header (1 = Ed25519).
pub const ALG_ED25519: u8 = 1;
pub const PUBLIC_KEY_LEN: usize = 32;
pub const SECRET_KEY_LEN: usize = 32;
pub const SIGNATURE_LEN: usize = 64;
/// Key ids are the first 8 bytes of BLAKE3(public key), in hex.
pub const KEY_ID_BYTES: usize = 8;
pub const KEY_ID_HEX_LEN: usize = KEY_ID_BYTES * 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignError {
    InvalidSecretKey,
    InvalidPublicKey,
    InvalidSignature,
    RngUnavailable,
}

impl std::fmt::Display for SignError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSecretKey => write!(f, "invalid Ed25519 secret key"),
            Self::InvalidPublicKey => write!(f, "invalid Ed25519 public key"),
            Self::InvalidSignature => write!(f, "invalid Ed25519 signature"),
            Self::RngUnavailable => write!(f, "OS random generator unavailable"),
        }
    }
}

impl std::error::Error for SignError {}

/// A key pair kept as raw bytes so callers never see a library type.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyPair {
    secret: [u8; SECRET_KEY_LEN],
    public: [u8; PUBLIC_KEY_LEN],
}

impl std::fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyPair")
            .field("public", &hex(&self.public))
            .finish_non_exhaustive()
    }
}

impl KeyPair {
    /// Generate a new key pair from the OS RNG.
    pub fn generate() -> Result<Self, SignError> {
        let mut secret = [0u8; SECRET_KEY_LEN];
        use rand_core::RngCore;
        OsRng
            .try_fill_bytes(&mut secret)
            .map_err(|_| SignError::RngUnavailable)?;
        Self::from_secret(secret)
    }

    /// Derive the public key from an existing 32-byte secret.
    pub fn from_secret(secret: [u8; SECRET_KEY_LEN]) -> Result<Self, SignError> {
        let signing = SigningKey::from_bytes(&secret);
        let public = signing.verifying_key().to_bytes();
        Ok(Self { secret, public })
    }

    pub fn secret_bytes(&self) -> &[u8; SECRET_KEY_LEN] {
        &self.secret
    }

    pub fn public_bytes(&self) -> &[u8; PUBLIC_KEY_LEN] {
        &self.public
    }

    /// Key id as the 16-character hex string used by `.metro/keys/`.
    pub fn key_id(&self) -> String {
        key_id(&self.public)
    }

    pub fn sign(&self, message: &[u8]) -> Result<[u8; SIGNATURE_LEN], SignError> {
        sign(&self.secret, message)
    }
}

/// Sign `message` with a raw secret key.
pub fn sign(
    secret: &[u8; SECRET_KEY_LEN],
    message: &[u8],
) -> Result<[u8; SIGNATURE_LEN], SignError> {
    let signing = SigningKey::from_bytes(secret);
    Ok(signing.sign(message).to_bytes())
}

/// Verify a raw Ed25519 signature. Returns false for malformed input.
pub fn verify(public: &[u8; PUBLIC_KEY_LEN], message: &[u8], signature: &[u8]) -> bool {
    let Ok(key) = VerifyingKey::from_bytes(public) else {
        return false;
    };
    let Ok(bytes): Result<[u8; SIGNATURE_LEN], _> = signature.try_into() else {
        return false;
    };
    let signature = Signature::from_bytes(&bytes);
    key.verify_strict(message, &signature).is_ok()
}

/// Derive the public key for a secret. Used when loading a key file.
pub fn public_from_secret(
    secret: &[u8; SECRET_KEY_LEN],
) -> Result<[u8; PUBLIC_KEY_LEN], SignError> {
    Ok(SigningKey::from_bytes(secret).verifying_key().to_bytes())
}

/// `BLAKE3(public)[..8]` as lowercase hex.
pub fn key_id(public: &[u8; PUBLIC_KEY_LEN]) -> String {
    let hash = blake3::hash(public);
    hex(&hash.as_bytes()[..KEY_ID_BYTES])
}

/// Message bytes covered by a commit signature: domain prefix + unsigned payload.
pub fn commit_message(payload: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(SIGNING_DOMAIN.len() + payload.len());
    message.extend_from_slice(SIGNING_DOMAIN);
    message.extend_from_slice(payload);
    message
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 8032 §7.1 TEST 1: empty message.
    const SECRET: [u8; 32] = [
        0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec, 0x2c,
        0xc4, 0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03, 0x1c, 0xae,
        0x7f, 0x60,
    ];
    const PUBLIC: [u8; 32] = [
        0xd7, 0x5a, 0x98, 0x01, 0x82, 0xb1, 0x0a, 0xb7, 0xd5, 0x4b, 0xfe, 0xd3, 0xc9, 0x64, 0x07,
        0x3a, 0x0e, 0xe1, 0x72, 0xf3, 0xda, 0xa6, 0x23, 0x25, 0xaf, 0x02, 0x1a, 0x68, 0xf7, 0x07,
        0x51, 0x1a,
    ];

    #[test]
    fn derives_the_rfc8032_public_key() {
        let pair = KeyPair::from_secret(SECRET).unwrap();
        assert_eq!(pair.public_bytes(), &PUBLIC);
    }

    #[test]
    fn signs_and_verifies_and_rejects_tampering() {
        let pair = KeyPair::from_secret(SECRET).unwrap();
        let signature = sign(pair.secret_bytes(), b"metro").unwrap();
        assert!(verify(&PUBLIC, b"metro", &signature));
        assert!(!verify(&PUBLIC, b"metrO", &signature));
        let mut bad = signature;
        bad[0] ^= 0xff;
        assert!(!verify(&PUBLIC, b"metro", &bad));
        assert!(!verify(&PUBLIC, b"metro", &[0u8; 3]));
    }

    #[test]
    fn generates_distinct_keys_and_stable_ids() {
        let first = KeyPair::generate().unwrap();
        let second = KeyPair::generate().unwrap();
        assert_ne!(first.public_bytes(), second.public_bytes());
        assert_eq!(first.key_id().len(), KEY_ID_HEX_LEN);
        assert_eq!(first.key_id(), key_id(first.public_bytes()));
        assert_ne!(first.key_id(), second.key_id());
    }

    #[test]
    fn key_id_is_blake3_prefix() {
        let id = key_id(&PUBLIC);
        let hash = blake3::hash(&PUBLIC);
        assert_eq!(id, hex(&hash.as_bytes()[..KEY_ID_BYTES]));
    }

    #[test]
    fn commit_message_is_domain_separated() {
        let message = commit_message(b"payload");
        assert!(message.starts_with(SIGNING_DOMAIN));
        assert!(message.ends_with(b"payload"));
        assert_ne!(message, b"payload".to_vec());
    }
}
