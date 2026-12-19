use anyhow::{Result, bail};
use base64::Engine;
use grammers_session::SessionData;
use grammers_session::storages::MemorySession;

/// Decoded Pyrogram v2 session string (`>BI?256sQ?`, 271 packed bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPyrogramSession {
    pub dc_id: u8,
    pub api_id: u32,
    pub test_mode: bool,
    pub auth_key: [u8; 256],
    pub user_id: u64,
    pub is_bot: bool,
}

/// Decodes an existing Pyrogram Base64 session string (e.g., from MongoDB `USER_SESSION_STRING`)
/// so the Rust companion client can reuse the 4GB premium session without forcing re-login.
pub fn decode_pyrogram_session_string(session_str: &str) -> Result<DecodedPyrogramSession> {
    let trimmed = session_str.trim();
    if trimmed.is_empty() {
        bail!("Empty session string");
    }
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(trimmed))?;

    if raw.len() != 271 {
        bail!(
            "Unexpected Pyrogram session byte length: {} (expected 271)",
            raw.len()
        );
    }

    let dc_id = raw[0];
    let api_id = u32::from_be_bytes([raw[1], raw[2], raw[3], raw[4]]);
    let test_mode = raw[5] != 0;
    let mut auth_key = [0u8; 256];
    auth_key.copy_from_slice(&raw[6..262]);
    let user_id = u64::from_be_bytes(raw[262..270].try_into()?);
    let is_bot = raw[270] != 0;

    Ok(DecodedPyrogramSession {
        dc_id,
        api_id,
        test_mode,
        auth_key,
        user_id,
        is_bot,
    })
}

/// Converts a decoded Pyrogram session into a populated `grammers_session::storages::MemorySession`.
pub async fn into_grammers_memory_session(
    decoded: &DecodedPyrogramSession,
) -> Result<MemorySession> {
    let mut data = SessionData {
        home_dc: i32::from(decoded.dc_id),
        ..SessionData::default()
    };
    if let Some(opt) = data.dc_options.get_mut(&i32::from(decoded.dc_id)) {
        opt.auth_key = Some(decoded.auth_key);
    } else {
        bail!("Unknown DC id {} in Pyrogram session", decoded.dc_id);
    }
    let session = MemorySession::default();
    let _ = data.import_to(&session).await;
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use grammers_session::Session;

    #[tokio::test]
    async fn converts_pyrogram_session_into_grammers_session() {
        let mut packed = Vec::with_capacity(271);
        packed.push(2); // dc_id = 2
        packed.extend_from_slice(&28264594_u32.to_be_bytes());
        packed.push(0); // prod
        packed.extend_from_slice(&[0x5A_u8; 256]);
        packed.extend_from_slice(&8093380715_u64.to_be_bytes());
        packed.push(0); // user session

        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&packed);
        assert_eq!(b64.len(), 362.min(b64.len()));
        let decoded = decode_pyrogram_session_string(&b64).unwrap();
        assert_eq!(decoded.dc_id, 2);
        assert_eq!(decoded.user_id, 8093380715);

        let session = into_grammers_memory_session(&decoded).await.unwrap();
        assert_eq!(session.home_dc_id().unwrap(), 2);
        let opt = session
            .dc_option(2)
            .expect("dc lookup")
            .expect("dc 2 present");
        assert_eq!(opt.auth_key, Some([0x5A_u8; 256]));
    }
}
