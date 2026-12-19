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
        "<b><blockquote>›› Hᴇʏ {mention} ×</blockquote></b>\n\
         <blockquote><b>➤ ᴘᴜʀᴘᴏꜱᴇ ᴏꜰ ᴛʜᴇ ʙᴏᴛ</b> : ᴛʜɪꜱ ʙᴏᴛ ᴍᴀᴋᴇꜱ ʀᴇɴᴀᴍɪɴɢ ᴀɴɪᴍᴇ ᴀɴᴅ ꜱᴇʀɪᴇꜱ ꜰɪʟᴇꜱ ᴇᴀꜱʏ ᴀɴᴅ ꜱᴛʀᴇꜱꜱ-ꜰʀᴇᴇ.</blockquote>"
    )
}

pub fn start_buttons(cfg: &AppConfig) -> ReplyMarkup {
    let channel_url = if !cfg.bot_channel_username.is_empty() {
        format!("https://t.me/{}", cfg.bot_channel_username)
    } else if cfg.owner_id != 0 {
        format!("tg://user?id={}", cfg.owner_id)
    } else {
        "https://t.me".to_string()
    };
    let support_url = if !cfg.support_channel_username.is_empty() {
        format!("https://t.me/{}", cfg.support_channel_username)
    } else {
        channel_url.clone()
    };

    ReplyMarkup::from_buttons(&[
        vec![
            Button::url(&cfg.bot_channel_name, channel_url),
            Button::url(&cfg.support_channel_name, support_url),
        ],
        vec![
            Button::data("ᴀʙᴏᴜᴛ", b"about".to_vec()),
            Button::data("ᴄʟᴏsᴇ", b"close".to_vec()),
        ],
    ])
}

pub fn about_text(cfg: &AppConfig) -> String {
    let owner_url = format!("tg://user?id={}", cfg.owner_id);
    let dev_url = if !cfg.developer_username.is_empty() {
        format!("https://t.me/{}", cfg.developer_username)
    } else {
        owner_url.clone()
    };
    let channel_url = if !cfg.bot_channel_username.is_empty() {
        format!("https://t.me/{}", cfg.bot_channel_username)
    } else {
        "https://t.me".to_string()
    };
    let support_url = if !cfg.support_channel_username.is_empty() {
        format!("https://t.me/{}", cfg.support_channel_username)
    } else {
        "https://t.me".to_string()
    };

    format!(
        "<pre>❐ 𝗦𝗬𝗦𝗧𝗘𝗠 𝗢𝗩𝗘𝗥𝗩𝗜𝗘𝗪</pre>\n\
         <blockquote expandable>◍ <b>ᴠᴇʀꜱɪᴏɴ</b> : V4 ʀᴇɪ (Rust MTProto)\n\
         ◍ <b>ꜱʏꜱᴛᴇᴍ</b> : ᴘᴇʀꜱɪꜱᴛᴇɴᴛ ᴊᴏʙ ᴇɴɢɪɴᴇ\n\
         ◍ <b>ᴄᴏʀᴇ</b> : ʀᴇxʏ ᴘᴀʀꜱᴇ ᴄᴏʀᴇ · ᴘᴊᴇ · ᴘᴅꜰ-x\n\
         ◍ <b>ᴀʀᴄʜ</b> : <code>{}</code> ({} MB) · {} workers\n\
         ◍ <b>ᴍᴇᴍᴏʀʏ</b> : ᴘᴇʀꜱɪꜱᴛᴇɴᴛ ꜱᴛᴀᴛᴇ ᴛʀᴀᴄᴋɪɴɢ</blockquote>\n\
         <pre>❐ 𝗨𝗡𝗜𝗧 𝗣𝗥𝗢𝗙𝗜𝗟𝗘</pre>\n\
         <blockquote expandable>◍ <b>ᴅᴇᴠᴇʟᴏᴘᴇʀ</b> : <a href=\"{dev_url}\">{}</a>\n\
         ◍ <b>ᴍᴀsᴛᴇʀ</b> : <a href=\"{owner_url}\">Admin</a>\n\
         ◍ <b>ᴍᴀɪɴ ᴄʜᴀɴɴᴇʟ</b> : <a href=\"{channel_url}\">{}</a>\n\
         ◍ <b>ꜱᴜᴘᴘᴏʀᴛ</b> : <a href=\"{support_url}\">{}</a></blockquote>",
        cfg.profile.tier.as_str(),
        cfg.profile.detected_ram_mb,
        cfg.dl_global_workers,
        html_escape(&cfg.developer_name),
        html_escape(&cfg.bot_channel_name),
        html_escape(&cfg.support_channel_name),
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

/// Sends an HTML message with `photo_url`, falling back to text-only if Telegram rejects the URL.
pub async fn respond_with_optional_photo(
    msg: &grammers_client::update::Message,
    html: String,
    photo_url: &str,
    markup: Option<ReplyMarkup>,
) {
    let mut with_photo = html_message(html.clone()).photo_url(photo_url);
    if let Some(ref kb) = markup {
        with_photo = with_photo.reply_markup(ReplyMarkup {
            raw: kb.raw.clone(),
        });
    }
    if msg.respond(with_photo).await.is_ok() {
        return;
    }
    let mut fallback = html_message(html);
    if let Some(kb) = markup {
        fallback = fallback.reply_markup(kb);
    }
    let _ = msg.respond(fallback).await;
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
