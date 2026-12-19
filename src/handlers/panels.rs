use crate::config::AppConfig;
use crate::db::models::UserDoc;
use grammers_client::message::{Button, InputMessage, ReplyMarkup};

pub fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn start_text(mention: &str) -> String {
    format!(
        "<blockquote><b>✦ ᴡᴇʟᴄᴏᴍᴇ {mention}</b></blockquote>\n\
         <blockquote>›› <i>Fast native Rust MTProto AutoRename bot with multi-bot worker pooling, \
         4GB companion uploads, custom templates, metadata &amp; media pipelines.</i></blockquote>"
    )
}

pub fn start_buttons(cfg: &AppConfig) -> ReplyMarkup {
    let dev_url = if !cfg.bot_channel_username.is_empty() {
        format!("https://t.me/{}", cfg.bot_channel_username)
    } else if cfg.owner_id != 0 {
        format!("tg://user?id={}", cfg.owner_id)
    } else {
        "https://t.me".to_string()
    };

    ReplyMarkup::from_buttons(&[
        vec![Button::url("ᴅᴇᴠ / ᴜᴘᴅᴀᴛᴇs", dev_url)],
        vec![
            Button::data("ᴀʙᴏᴜᴛ", b"about".to_vec()),
            Button::data("ᴄʟᴏsᴇ", b"close".to_vec()),
        ],
    ])
}

pub fn about_text(cfg: &AppConfig) -> String {
    format!(
        "<blockquote><b>✦ ᴀʙᴏᴜᴛ ᴀᴜᴛᴏʀᴇɴᴀᴍᴇ-ʀs</b></blockquote>\n\
         <blockquote>\
         • <b>Engine:</b> Rust MTProto (grammers 0.12)\n\
         • <b>RAM Tier:</b> <code>{}</code> ({} MB)\n\
         • <b>Download Engine:</b> <code>{}</code>\n\
         • <b>Workers:</b> <code>{}</code> global\n\
         • <b>Upload Streams:</b> <code>{}</code>\
         </blockquote>",
        cfg.profile.tier.as_str(),
        cfg.profile.detected_ram_mb,
        html_escape(&cfg.download_engine),
        cfg.dl_global_workers,
        cfg.upload_workers
    )
}

pub fn back_close_buttons() -> ReplyMarkup {
    ReplyMarkup::from_buttons(&[vec![
        Button::data("ʙᴀᴄᴋ", b"home".to_vec()),
        Button::data("ᴄʟᴏsᴇ", b"close".to_vec()),
    ]])
}

pub fn close_msg_buttons() -> ReplyMarkup {
    ReplyMarkup::from_buttons(&[vec![Button::data("✘ Cʟᴏꜱᴇ Pᴀɴᴇʟ", b"close_msg".to_vec())]])
}

pub fn mode_panel(user_id: i64, current_mode: &str) -> (String, ReplyMarkup) {
    let mode_norm = current_mode.to_ascii_lowercase();
    let label = |name: &str, key: &str| {
        if mode_norm == key {
            format!("✅ {name}")
        } else {
            name.to_string()
        }
    };

    let text = format!(
        "<blockquote><b>⚙ ʀᴇɴᴀᴍᴇ ᴍᴏᴅᴇ sᴇᴛᴛɪɴɢs</b></blockquote>\n\
         <blockquote>• Current Mode: <code>{}</code></blockquote>",
        html_escape(&mode_norm)
    );

    let markup = ReplyMarkup::from_buttons(&[
        vec![
            Button::data(
                label("Auto", "auto"),
                format!("rmode:set:auto:{user_id}").into_bytes(),
            ),
            Button::data(
                label("Manual", "manual"),
                format!("rmode:set:manual:{user_id}").into_bytes(),
            ),
        ],
        vec![Button::data(
            "✘ Close",
            format!("rmode:close:{user_id}").into_bytes(),
        )],
    ]);
    (text, markup)
}

pub fn admin_mode_panel(is_on: bool) -> (String, ReplyMarkup) {
    let status = if is_on {
        "🟢 Aᴄᴛɪᴠᴇ : Pʀɪᴠᴀᴛᴇ (Aᴅᴍɪɴꜱ Oɴʟʏ)"
    } else {
        "🔴 Aᴄᴛɪᴠᴇ : Pᴜʙʟɪᴄ (Aʟʟ Uꜱᴇʀꜱ)"
    };
    let toggle = if is_on {
        "🔓 Sᴡɪᴛᴄʜ ᴛᴏ Pᴜʙʟɪᴄ Mᴏᴅᴇ"
    } else {
        "🔒 Sᴡɪᴛᴄʜ ᴛᴏ Pʀɪᴠᴀᴛᴇ Mᴏᴅᴇ"
    };
    let text = format!(
        "<blockquote><b>🛡 ᴀᴅᴍɪɴ ᴍᴏᴅᴇ ᴄᴏɴᴛʀᴏʟ</b></blockquote>\n\
         <blockquote>• Status: <b>{status}</b></blockquote>"
    );
    let markup = ReplyMarkup::from_buttons(&[
        vec![Button::data(status, b"ignore_admin_status".to_vec())],
        vec![Button::data(toggle, b"toggle_admin_mode".to_vec())],
        vec![Button::data("✘ Cʟᴏꜱᴇ Pᴀɴᴇʟ", b"close_msg".to_vec())],
    ]);
    (text, markup)
}

pub fn user_info_text(user: &UserDoc, is_admin: bool, is_premium: bool) -> String {
    let role = if is_admin {
        "Admin"
    } else if is_premium {
        "Premium"
    } else {
        "Free"
    };
    let tmpl = user
        .format_template
        .as_deref()
        .map(html_escape)
        .unwrap_or_else(|| "Not set".to_string());
    format!(
        "<blockquote><b>👤 ᴜsᴇʀ ɪɴғᴏ</b></blockquote>\n\
         <blockquote>\
         • <b>ID:</b> <code>{}</code>\n\
         • <b>Role:</b> <code>{role}</code>\n\
         • <b>Tokens:</b> <code>{}</code>\n\
         • <b>Media Type:</b> <code>{}</code>\n\
         • <b>Rename Mode:</b> <code>{}</code>\n\
         • <b>Format:</b> <code>{tmpl}</code>\
         </blockquote>",
        user.id,
        user.token,
        html_escape(&user.media_type),
        html_escape(&user.rename_mode)
    )
}

pub fn html_message(text: String) -> InputMessage {
    InputMessage::new().html(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_escape_neutralizes_special_chars() {
        assert_eq!(
            html_escape("<script>\"a&b\"</script>"),
            "&lt;script&gt;&quot;a&amp;b&quot;&lt;/script&gt;"
        );
    }

    #[test]
    fn panel_builders_emit_expected_callback_data() {
        let cfg = AppConfig::from_env();
        let _start_kb = start_buttons(&cfg);
        let (mode_txt, _mode_kb) = mode_panel(42, "manual");
        assert!(mode_txt.contains("manual"));
        let (adm_txt, _adm_kb) = admin_mode_panel(true);
        assert!(adm_txt.contains("Pʀɪᴠᴀᴛᴇ"));
        let u = UserDoc::default_for(42, 200);
        let info = user_info_text(&u, false, false);
        assert!(info.contains("42"));
        assert!(info.contains("200"));
    }
}
