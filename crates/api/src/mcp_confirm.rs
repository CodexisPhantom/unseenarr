//! HMAC sealing for destructive MCP confirmations (ADR 0015, issue #528).
//!
//! A confirmation token binds the API key that asked, the tool name, the exact
//! arguments and an expiry. It is signed with a key derived from the root
//! secret and carries no data that the client is not allowed to read. Each
//! token carries a random nonce, and the outstanding nonces are kept until the
//! first terminal response or their expiry.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// How long a destructive confirmation stays valid.
pub(crate) const DEFAULT_TTL: Duration = Duration::from_secs(120);

const VERSION: &str = "v1";
const KEY_LABEL: &[u8] = b"unseen mcp confirmation v1";
const MAX_OUTSTANDING_NONCES: usize = 1024;

type HmacSha256 = Hmac<Sha256>;

/// Why a confirmation token was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfirmationError {
    Invalid,
    Expired,
}

#[derive(Debug, Serialize, Deserialize)]
struct Payload {
    key_id: i32,
    tool: String,
    arguments: Value,
    nonce: String,
    expires_at_ms: u64,
}

/// A token issued for one destructive call.
pub(crate) struct Issued {
    pub token: String,
    pub nonce: String,
    pub expires_at_ms: u64,
}

/// A token that passed signature, binding and expiry checks.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Verified {
    pub nonce: String,
}

/// Outstanding confirmation nonces, bounded and evicted by expiry.
#[derive(Clone, Default)]
pub(crate) struct Outstanding {
    nonces: Arc<Mutex<HashMap<String, u64>>>,
}

impl Outstanding {
    /// Records a freshly issued nonce and drops expired or excess entries.
    pub(crate) fn issue(&self, nonce: String, expires_at_ms: u64, now_ms: u64) {
        let mut nonces = self.nonces.lock().unwrap_or_else(PoisonError::into_inner);
        nonces.retain(|_, expiry| *expiry > now_ms);
        while nonces.len() >= MAX_OUTSTANDING_NONCES {
            let Some(oldest) = nonces
                .iter()
                .min_by_key(|(_, expiry)| **expiry)
                .map(|(nonce, _)| nonce.clone())
            else {
                break;
            };
            nonces.remove(&oldest);
        }
        nonces.insert(nonce, expires_at_ms);
    }

    /// Consumes a nonce once. A replay or an expired nonce returns false.
    pub(crate) fn consume(&self, nonce: &str, now_ms: u64) -> bool {
        let mut nonces = self.nonces.lock().unwrap_or_else(PoisonError::into_inner);
        nonces
            .remove(nonce)
            .is_some_and(|expires_at_ms| expires_at_ms > now_ms)
    }

    /// Drops a nonce that will never receive a terminal response.
    pub(crate) fn cancel(&self, nonce: &str) {
        self.nonces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(nonce);
    }
}

/// Derives the confirmation HMAC key from the root secret.
pub(crate) fn derive_key(secret: &str) -> [u8; 32] {
    // Start from the secret digest so the output buffer holds no constant
    // key-shaped value before HKDF expand overwrites all 32 bytes.
    let mut key: [u8; 32] = Sha256::digest(secret.as_bytes()).into();
    Hkdf::<Sha256>::new(None, secret.as_bytes())
        .expand(KEY_LABEL, &mut key)
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    key
}

/// The current time in Unix milliseconds.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Signs the confirmation for one key, tool and exact arguments.
pub(crate) fn seal(
    key: &[u8; 32],
    key_id: i32,
    tool: &str,
    arguments: &Value,
    ttl: Duration,
    now_ms: u64,
) -> Result<Issued, ConfirmationError> {
    let expires_at_ms = now_ms.saturating_add(u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX));
    let nonce = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 16]>());
    let payload = Payload {
        key_id,
        tool: tool.to_owned(),
        arguments: arguments.clone(),
        nonce: nonce.clone(),
        expires_at_ms,
    };
    let payload_bytes = serde_json::to_vec(&payload).map_err(|_| ConfirmationError::Invalid)?;
    let body = URL_SAFE_NO_PAD.encode(payload_bytes);
    let signed = format!("{VERSION}.{body}");
    let mut mac = HmacSha256::new_from_slice(key).map_err(|_| ConfirmationError::Invalid)?;
    mac.update(signed.as_bytes());
    let tag = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    Ok(Issued {
        token: format!("{signed}.{tag}"),
        nonce,
        expires_at_ms,
    })
}

/// Checks a token against the current key, tool, arguments and time.
pub(crate) fn open(
    key: &[u8; 32],
    token: &str,
    key_id: i32,
    tool: &str,
    arguments: &Value,
    now_ms: u64,
) -> Result<Verified, ConfirmationError> {
    let mut parts = token.split('.');
    let (Some(version), Some(body), Some(tag), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ConfirmationError::Invalid);
    };
    if version != VERSION || body.is_empty() || tag.is_empty() {
        return Err(ConfirmationError::Invalid);
    }
    let tag = URL_SAFE_NO_PAD
        .decode(tag)
        .map_err(|_| ConfirmationError::Invalid)?;
    let signed = format!("{version}.{body}");
    let mut mac = HmacSha256::new_from_slice(key).map_err(|_| ConfirmationError::Invalid)?;
    mac.update(signed.as_bytes());
    mac.verify_slice(&tag)
        .map_err(|_| ConfirmationError::Invalid)?;
    let payload = URL_SAFE_NO_PAD
        .decode(body)
        .map_err(|_| ConfirmationError::Invalid)?;
    let payload: Payload =
        serde_json::from_slice(&payload).map_err(|_| ConfirmationError::Invalid)?;
    if payload.nonce.is_empty()
        || payload.key_id != key_id
        || payload.tool != tool
        || payload.arguments != *arguments
    {
        return Err(ConfirmationError::Invalid);
    }
    if payload.expires_at_ms <= now_ms {
        return Err(ConfirmationError::Expired);
    }
    Ok(Verified {
        nonce: payload.nonce,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key() -> [u8; 32] {
        derive_key(&format!("test confirmation key {}", std::process::id()))
    }

    fn other_key() -> [u8; 32] {
        derive_key(&format!("other confirmation key {}", std::process::id()))
    }

    #[test]
    fn derived_keys_depend_on_the_secret() {
        assert_eq!(derive_key("one"), derive_key("one"));
        assert_ne!(derive_key("one"), derive_key("two"));
    }

    #[test]
    fn sealed_confirmation_round_trips_for_the_same_request() {
        let args = json!({ "id": 7 });
        let key = key();
        let issued = seal(&key, 3, "delete_movie", &args, DEFAULT_TTL, 1_000).unwrap();
        let verified = open(&key, &issued.token, 3, "delete_movie", &args, 1_001).unwrap();
        assert_eq!(verified.nonce, issued.nonce);
    }

    #[test]
    fn tampered_arguments_tool_or_key_are_refused() {
        let args = json!({ "id": 7 });
        let key = key();
        let issued = seal(&key, 3, "delete_movie", &args, DEFAULT_TTL, 1_000).unwrap();
        assert_eq!(
            open(
                &key,
                &issued.token,
                3,
                "delete_movie",
                &json!({ "id": 8 }),
                1_001
            ),
            Err(ConfirmationError::Invalid)
        );
        assert_eq!(
            open(&key, &issued.token, 3, "delete_show", &args, 1_001),
            Err(ConfirmationError::Invalid)
        );
        assert_eq!(
            open(&key, &issued.token, 4, "delete_movie", &args, 1_001),
            Err(ConfirmationError::Invalid)
        );
        assert_eq!(
            open(&other_key(), &issued.token, 3, "delete_movie", &args, 1_001),
            Err(ConfirmationError::Invalid)
        );
    }

    #[test]
    fn expired_tokens_are_refused() {
        let args = json!({ "id": 7 });
        let key = key();
        let issued = seal(&key, 3, "delete_movie", &args, DEFAULT_TTL, 1_000).unwrap();
        let expires_at_ms = 1_000 + u64::try_from(DEFAULT_TTL.as_millis()).unwrap();
        assert!(
            open(
                &key,
                &issued.token,
                3,
                "delete_movie",
                &args,
                expires_at_ms - 1
            )
            .is_ok()
        );
        assert_eq!(
            open(&key, &issued.token, 3, "delete_movie", &args, expires_at_ms),
            Err(ConfirmationError::Expired)
        );
    }

    #[test]
    fn malformed_and_modified_tokens_are_refused() {
        let args = json!({ "id": 7 });
        let key = key();
        let issued = seal(&key, 3, "delete_movie", &args, DEFAULT_TTL, 1_000).unwrap();
        let token = issued.token.clone();
        for bad in [
            String::new(),
            "not-a-token".to_owned(),
            token.replacen("v1.", "v2.", 1),
            format!("{token}x"),
        ] {
            assert!(open(&key, &bad, 3, "delete_movie", &args, 1_001).is_err());
        }
        let mut parts: Vec<&str> = token.split('.').collect();
        let flipped = if parts[1].starts_with('A') {
            format!("B{}", &parts[1][1..])
        } else {
            format!("A{}", &parts[1][1..])
        };
        parts[1] = &flipped;
        let tampered = parts.join(".");
        assert!(open(&key, &tampered, 3, "delete_movie", &args, 1_001).is_err());
    }

    fn nonce(label: &str) -> String {
        format!("{label}-{}", std::process::id())
    }

    #[test]
    fn outstanding_nonces_are_single_use_and_expire() {
        let store = Outstanding::default();
        let first = nonce("first");
        store.issue(first.clone(), 2_000, 1_000);
        assert!(store.consume(&first, 1_001));
        assert!(!store.consume(&first, 1_002));

        let second = nonce("second");
        store.issue(second.clone(), 2_000, 1_000);
        assert!(!store.consume(&second, 2_000));

        let cancelled = nonce("cancelled");
        store.issue(cancelled.clone(), 2_000, 1_000);
        store.cancel(&cancelled);
        assert!(!store.consume(&cancelled, 1_001));
    }

    #[test]
    fn outstanding_nonces_are_bounded_and_expired_entries_are_pruned() {
        let store = Outstanding::default();
        for index in 0..MAX_OUTSTANDING_NONCES {
            store.issue(format!("nonce-{index}"), 2_000, 1_000);
        }
        store.issue(nonce("extra"), 2_000, 1_000);
        assert_eq!(store.nonces.lock().unwrap().len(), MAX_OUTSTANDING_NONCES);

        let fresh = nonce("fresh");
        store.issue(fresh.clone(), 5_000, 3_000);
        let nonces = store.nonces.lock().unwrap();
        assert_eq!(nonces.len(), 1);
        assert!(nonces.contains_key(&fresh));
    }
}
