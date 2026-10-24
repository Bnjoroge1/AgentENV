//! Authenticated protection for per-drive LUKS passphrases.
//!
//! Each drive owns a random 512-bit LUKS passphrase. Only the ciphertext is
//! persisted; it is wrapped with AES-256-GCM under the engine master key with
//! the drive UUID as associated data. The master key is a separate managed
//! secret and is never derived from drive identifiers or regenerated once
//! drive records exist.

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine;
use rand::rngs::SysRng;
use rand::TryRng;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::DriveError;

pub(crate) const MASTER_KEY_BYTES: usize = 32;
pub(crate) const DRIVE_KEY_BYTES: usize = 64;

const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
const ALGORITHM: &str = "AES-256-GCM";
const WRAP_CONTEXT: &str = "aenv-drive-key-v1:";

/// Persisted, authenticated envelope around a per-drive LUKS passphrase.
///
/// The plaintext passphrase must never be serialized, logged, or placed in a
/// command line.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DriveKeyEnvelope {
    pub algorithm: String,
    pub nonce: String,
    pub ciphertext: String,
}

pub(crate) fn generate_master_key() -> Result<Zeroizing<Vec<u8>>, DriveError> {
    random_bytes::<MASTER_KEY_BYTES>().map(|bytes| Zeroizing::new(bytes.to_vec()))
}

pub(crate) fn generate_drive_key() -> Result<Zeroizing<Vec<u8>>, DriveError> {
    random_bytes::<DRIVE_KEY_BYTES>().map(|bytes| Zeroizing::new(bytes.to_vec()))
}

pub(crate) fn parse_master_key(encoded: &str) -> Result<Zeroizing<Vec<u8>>, DriveError> {
    let encoded = encoded.trim();
    if encoded.len() != MASTER_KEY_BYTES * 2 {
        return Err(DriveError::Backend(format!(
            "managed drive master key must encode exactly {MASTER_KEY_BYTES} bytes"
        )));
    }
    let decoded = Zeroizing::new(hex::decode(encoded).map_err(|error| {
        DriveError::Backend(format!(
            "managed drive master key is not valid hex: {error}"
        ))
    })?);
    if decoded.len() != MASTER_KEY_BYTES {
        return Err(DriveError::Backend(format!(
            "managed drive master key must be {MASTER_KEY_BYTES} bytes"
        )));
    }
    Ok(decoded)
}

pub(crate) fn encode_master_key(key: &[u8]) -> Result<String, DriveError> {
    if key.len() != MASTER_KEY_BYTES {
        return Err(DriveError::Backend(format!(
            "managed drive master key must be {MASTER_KEY_BYTES} bytes"
        )));
    }
    Ok(hex::encode(key))
}

pub(crate) fn wrap_drive_key(
    master_key: &[u8],
    drive_id: &str,
    drive_key: &[u8],
) -> Result<DriveKeyEnvelope, DriveError> {
    if master_key.len() != MASTER_KEY_BYTES {
        return Err(DriveError::Backend(format!(
            "managed drive master key must be {MASTER_KEY_BYTES} bytes"
        )));
    }
    if drive_key.len() != DRIVE_KEY_BYTES {
        return Err(DriveError::Backend(format!(
            "managed drive key must be {DRIVE_KEY_BYTES} bytes"
        )));
    }

    let cipher = Aes256Gcm::new_from_slice(master_key)
        .map_err(|_| DriveError::Backend("initialize drive key cipher".to_owned()))?;
    let nonce_bytes = random_bytes::<NONCE_BYTES>()?;
    let associated_data = associated_data(drive_id);
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: drive_key,
                aad: associated_data.as_bytes(),
            },
        )
        .map_err(|_| DriveError::Backend("encrypt managed drive key".to_owned()))?;

    Ok(DriveKeyEnvelope {
        algorithm: ALGORITHM.to_owned(),
        nonce: STANDARD_NO_PAD.encode(nonce_bytes),
        ciphertext: STANDARD_NO_PAD.encode(ciphertext),
    })
}

pub(crate) fn unwrap_drive_key(
    master_key: &[u8],
    drive_id: &str,
    envelope: &DriveKeyEnvelope,
) -> Result<Zeroizing<Vec<u8>>, DriveError> {
    if envelope.algorithm != ALGORITHM {
        return Err(DriveError::Backend(format!(
            "unsupported managed drive key envelope algorithm '{}'",
            envelope.algorithm
        )));
    }
    if master_key.len() != MASTER_KEY_BYTES {
        return Err(DriveError::Backend(format!(
            "managed drive master key must be {MASTER_KEY_BYTES} bytes"
        )));
    }

    let nonce = Zeroizing::new(STANDARD_NO_PAD.decode(envelope.nonce.as_bytes()).map_err(
        |error| DriveError::Backend(format!("invalid managed drive key nonce: {error}")),
    )?);
    if nonce.len() != NONCE_BYTES {
        return Err(DriveError::Backend(
            "invalid managed drive key nonce length".to_owned(),
        ));
    }
    let ciphertext = Zeroizing::new(
        STANDARD_NO_PAD
            .decode(envelope.ciphertext.as_bytes())
            .map_err(|error| {
                DriveError::Backend(format!("invalid managed drive key ciphertext: {error}"))
            })?,
    );
    if ciphertext.len() < TAG_BYTES {
        return Err(DriveError::Backend(
            "invalid managed drive key ciphertext length".to_owned(),
        ));
    }

    let cipher = Aes256Gcm::new_from_slice(master_key)
        .map_err(|_| DriveError::Backend("initialize drive key cipher".to_owned()))?;
    let associated_data = associated_data(drive_id);
    let plaintext = Zeroizing::new(
        cipher
            .decrypt(
                Nonce::from_slice(nonce.as_slice()),
                Payload {
                    msg: ciphertext.as_slice(),
                    aad: associated_data.as_bytes(),
                },
            )
            .map_err(|_| {
                DriveError::Backend(
                    "managed drive key failed authentication; refusing to open the drive"
                        .to_owned(),
                )
            })?,
    );
    if plaintext.len() != DRIVE_KEY_BYTES {
        return Err(DriveError::Backend(
            "managed drive key has an unexpected length".to_owned(),
        ));
    }
    Ok(plaintext)
}

fn associated_data(drive_id: &str) -> String {
    format!("{WRAP_CONTEXT}{drive_id}")
}

fn random_bytes<const N: usize>() -> Result<[u8; N], DriveError> {
    let mut bytes = [0_u8; N];
    SysRng
        .try_fill_bytes(&mut bytes)
        .map_err(|error| DriveError::Backend(format!("generate random bytes: {error:?}")))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_key_round_trip_is_bound_to_drive_id() {
        let master = Zeroizing::new(vec![7_u8; MASTER_KEY_BYTES]);
        let key = Zeroizing::new(vec![9_u8; DRIVE_KEY_BYTES]);
        let envelope = wrap_drive_key(master.as_slice(), "drive-a", key.as_slice()).unwrap();

        assert_eq!(envelope.algorithm, "AES-256-GCM");
        assert!(!envelope.ciphertext.contains("0909"));
        let opened = unwrap_drive_key(master.as_slice(), "drive-a", &envelope).unwrap();
        assert_eq!(opened.as_slice(), key.as_slice());

        let cross_drive = unwrap_drive_key(master.as_slice(), "drive-b", &envelope);
        assert!(matches!(cross_drive, Err(DriveError::Backend(_))));
    }

    #[test]
    fn tampered_envelope_is_rejected() {
        let master = Zeroizing::new(vec![1_u8; MASTER_KEY_BYTES]);
        let key = Zeroizing::new(vec![2_u8; DRIVE_KEY_BYTES]);
        let mut envelope = wrap_drive_key(master.as_slice(), "drive-a", key.as_slice()).unwrap();
        let mut bytes = STANDARD_NO_PAD
            .decode(envelope.ciphertext.as_bytes())
            .unwrap();
        bytes[0] ^= 0x80;
        envelope.ciphertext = STANDARD_NO_PAD.encode(bytes);
        assert!(matches!(
            unwrap_drive_key(master.as_slice(), "drive-a", &envelope),
            Err(DriveError::Backend(_))
        ));

        envelope.ciphertext = "not-base64!!".to_owned();
        assert!(matches!(
            unwrap_drive_key(master.as_slice(), "drive-a", &envelope),
            Err(DriveError::Backend(_))
        ));
    }

    #[test]
    fn master_key_encoding_is_strict() {
        let key = generate_master_key().unwrap();
        let encoded = encode_master_key(key.as_slice()).unwrap();
        let parsed = parse_master_key(&encoded).unwrap();
        assert_eq!(parsed.as_slice(), key.as_slice());

        assert!(parse_master_key("00").is_err());
        assert!(parse_master_key(&"z".repeat(MASTER_KEY_BYTES * 2)).is_err());
    }

    #[test]
    fn drive_keys_are_random() {
        let first = generate_drive_key().unwrap();
        let second = generate_drive_key().unwrap();
        assert_eq!(first.len(), DRIVE_KEY_BYTES);
        assert_ne!(first.as_slice(), second.as_slice());
    }
}
