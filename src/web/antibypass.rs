use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit},
};
use base64::Engine;
use dashmap::DashMap;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_NONCES: usize = 50_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenPayload {
    pub u: i64,    // user_id
    pub t: String, // token_id
    pub r: String, // destination URL
    pub e: u64,    // expiration unix timestamp
    pub n: String, // replay nonce
    pub s: String, // PoW seed
    pub d: usize,  // PoW difficulty (leading hex zeroes)
    pub p: String, // high-entropy padding
}

/// Cryptographic Anti-Bypass Engine matching helper/antibypass.py 1-to-1.
/// Produces 1000+ character AES-256-GCM tokens and enforces Proof-of-Work + replay protection.
pub struct AntiBypassEngine {
    cipher: Aes256Gcm,
    consumed_nonces: DashMap<String, u64>,
}

impl AntiBypassEngine {
    pub fn new(secret: &str) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(secret.as_bytes());
        let key_bytes = hasher.finalize();
        let cipher = Aes256Gcm::new_from_slice(&key_bytes).expect("SHA256 is 32 bytes");
        Self {
            cipher,
            consumed_nonces: DashMap::new(),
        }
    }

    pub fn generate_token(
        &self,
        user_id: i64,
        token_id: &str,
        destination_url: &str,
        ttl_seconds: u64,
        min_length: usize,
    ) -> Result<String, String> {
        let now = unix_now();
        let nonce_str = random_hex(24);
        let pow_seed = random_hex(16);

        let target_raw_bytes = (min_length * 3) / 4;
        let base_payload_size = destination_url.len() + token_id.len() + 120;
        let padding_len = target_raw_bytes.saturating_sub(base_payload_size).max(380);
        let padding_bytes = random_hex(padding_len);

        let payload = TokenPayload {
            u: user_id,
            t: token_id.to_string(),
            r: destination_url.to_string(),
            e: now + ttl_seconds,
            n: nonce_str,
            s: pow_seed,
            d: 3,
            p: padding_bytes,
        };

        let serialized = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
        let mut iv = [0u8; 12];
        rand::rng().fill_bytes(&mut iv);
        let ciphertext = self
            .cipher
            .encrypt(Nonce::from_slice(&iv), serialized.as_ref())
            .map_err(|e| e.to_string())?;

        let mut combined = Vec::with_capacity(12 + ciphertext.len());
        combined.extend_from_slice(&iv);
        combined.extend_from_slice(&ciphertext);

        let mut encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&combined);
        if encoded.len() < min_length {
            let needed = min_length - encoded.len() + 16;
            encoded.push('.');
            encoded.push_str(&random_urlsafe(needed));
        }
        Ok(encoded)
    }

    pub fn resolve_token(
        &self,
        token_str: &str,
        pow_nonce: Option<&str>,
        verify_pow: bool,
    ) -> Result<TokenPayload, String> {
        if token_str.len() < 100 {
            return Err("Invalid token structure".to_string());
        }

        let core = token_str.split('.').next().unwrap_or("");
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(core)
            .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(core))
            .map_err(|e| format!("Decryption failed: {e}"))?;

        if raw.len() < 28 {
            return Err("Malformed ciphertext payload".to_string());
        }

        let (iv, ct) = raw.split_at(12);
        let plaintext = self
            .cipher
            .decrypt(Nonce::from_slice(iv), ct)
            .map_err(|e| format!("Decryption failed: {e}"))?;
        let payload: TokenPayload =
            serde_json::from_slice(&plaintext).map_err(|e| format!("Decryption failed: {e}"))?;

        let now = unix_now();
        if now > payload.e {
            return Err("Verification link has expired. Please request a new one.".to_string());
        }

        if payload.n.is_empty() || self.consumed_nonces.contains_key(&payload.n) {
            return Err("Token has already been consumed.".to_string());
        }

        if verify_pow {
            let pow_seed = token_str.get(..32).unwrap_or("");
            let nonce_val = pow_nonce
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Missing Proof-of-Work challenge verification".to_string())?;
            let mut hasher = Sha256::new();
            hasher.update(format!("{pow_seed}:{nonce_val}").as_bytes());
            let hash_hex = hex_lower(&hasher.finalize());
            let prefix = "0".repeat(payload.d);
            if !hash_hex.starts_with(&prefix) {
                return Err("Invalid Proof-of-Work calculation".to_string());
            }
        }

        if self.consumed_nonces.len() >= MAX_NONCES {
            self.consumed_nonces.retain(|_, exp| *exp > now);
            if self.consumed_nonces.len() >= MAX_NONCES {
                let to_drop: Vec<String> = self
                    .consumed_nonces
                    .iter()
                    .take(MAX_NONCES / 2)
                    .map(|e| e.key().clone())
                    .collect();
                for k in to_drop {
                    self.consumed_nonces.remove(&k);
                }
            }
        }
        self.consumed_nonces.insert(payload.n.clone(), payload.e);

        if !(payload.r.starts_with("http://") || payload.r.starts_with("https://")) {
            return Err("Invalid destination link in token payload".to_string());
        }

        Ok(payload)
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn random_hex(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    rand::rng().fill_bytes(&mut buf);
    hex_lower(&buf)
}

fn random_urlsafe(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    rand::rng().fill_bytes(&mut buf);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0F) as usize] as char);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solve_pow(token: &str, difficulty: usize) -> String {
        let seed = &token[..32];
        let target = "0".repeat(difficulty);
        for i in 0_u64.. {
            let mut hasher = Sha256::new();
            hasher.update(format!("{seed}:{i}").as_bytes());
            let hex = hex_lower(&hasher.finalize());
            if hex.starts_with(&target) {
                return i.to_string();
            }
        }
        unreachable!()
    }

    #[test]
    fn generates_and_resolves_1000_char_token_with_pow_and_replay_protection() {
        let engine = AntiBypassEngine::new("unit-test-secret");
        let tok = engine
            .generate_token(777, "tok_abc", "https://example.com/short/1", 600, 1000)
            .expect("generate ok");
        assert!(tok.len() >= 1000, "token length was {}", tok.len());

        let pow_nonce = solve_pow(&tok, 3);
        let payload = engine
            .resolve_token(&tok, Some(&pow_nonce), true)
            .expect("resolve ok");
        assert_eq!(payload.u, 777);
        assert_eq!(payload.r, "https://example.com/short/1");

        // Second use must be blocked
        let replay = engine.resolve_token(&tok, Some(&pow_nonce), true);
        assert!(replay.is_err());
    }
}
