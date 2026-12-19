use anyhow::Result;
use chrono::{Duration as ChronoDuration, Utc};
use grammers_client::message::{Button, ReplyMarkup};
use grammers_client::update::{CallbackQuery, Message};

use crate::handlers::{BotContext, panels};
use crate::telegram::router::CommandRoute;

pub async fn dispatch_admin_command(
    ctx: &BotContext,
    msg: &Message,
    user_id: i64,
    route: CommandRoute,
    args: &str,
) -> Result<bool> {
    if !ctx.access.is_admin(user_id).await {
        return Ok(false);
    }

    match route {
        CommandRoute::Ban => {
            let mut parts = args.splitn(2, char::is_whitespace);
            let Some(target) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
                let _ = msg
                    .respond(panels::html_message(
                        "<blockquote><b>Usage:</b> <code>/ban &lt;user_id&gt; [reason]</code></blockquote>".to_string(),
                    ))
                    .await;
                return Ok(true);
            };
            let reason = parts.next().unwrap_or("Banned by admin").trim();
            ctx.db.ban_user(target, reason, 0).await?;
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote>✓ Banned <code>{target}</code> — <code>{}</code></blockquote>",
                        panels::html_escape(reason)
                    ))
                    .reply_markup(panels::close_msg_buttons()),
                )
                .await;
        }
        CommandRoute::Unban => {
            let Some(target) = args
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<i64>().ok())
            else {
                let _ = msg
                    .respond(panels::html_message(
                        "<blockquote><b>Usage:</b> <code>/unban &lt;user_id&gt;</code></blockquote>".to_string(),
                    ))
                    .await;
                return Ok(true);
            };
            ctx.db.unban_user(target).await?;
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote>✓ Unbanned <code>{target}</code></blockquote>"
                    ))
                    .reply_markup(panels::close_msg_buttons()),
                )
                .await;
        }
        CommandRoute::BanList => {
            let banned = ctx.db.list_banned_users(50).await?;
            let body = if banned.is_empty() {
                "<blockquote><i>No banned users.</i></blockquote>".to_string()
            } else {
                let lines: Vec<String> = banned
                    .iter()
                    .map(|(uid, r)| format!("• <code>{uid}</code> — {}", panels::html_escape(r)))
                    .collect();
                format!(
                    "<blockquote><b>🚫 Banned Users ({})</b></blockquote>\n<blockquote>{}</blockquote>",
                    banned.len(),
                    lines.join("\n")
                )
            };
            let _ = msg
                .respond(panels::html_message(body).reply_markup(panels::close_msg_buttons()))
                .await;
        }
        CommandRoute::AddAdmin => {
            if user_id != ctx.cfg.owner_id {
                return Ok(true);
            }
            if let Some(target) = args
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<i64>().ok())
            {
                ctx.db.add_admin(target).await?;
                ctx.access.sync_admins(&[target]).await;
                let _ = msg
                    .respond(panels::html_message(format!(
                        "<blockquote>✓ Added admin <code>{target}</code></blockquote>"
                    )))
                    .await;
            }
        }
        CommandRoute::RemoveAdmin => {
            if user_id != ctx.cfg.owner_id {
                return Ok(true);
            }
            if let Some(target) = args
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<i64>().ok())
            {
                ctx.db.remove_admin(target).await?;
                let _ = msg
                    .respond(panels::html_message(format!(
                        "<blockquote>✓ Removed admin <code>{target}</code></blockquote>"
                    )))
                    .await;
            }
        }
        CommandRoute::AdminsList => {
            let admins = ctx.db.get_admin_ids().await.unwrap_or_default();
            let lines: Vec<String> = admins
                .iter()
                .map(|id| format!("• <code>{id}</code>"))
                .collect();
            let body = format!(
                "<blockquote><b>🛡 Admins ({})</b></blockquote>\n<blockquote>{}</blockquote>",
                admins.len(),
                if lines.is_empty() {
                    "Owner only".to_string()
                } else {
                    lines.join("\n")
                }
            );
            let _ = msg
                .respond(panels::html_message(body).reply_markup(panels::close_msg_buttons()))
                .await;
        }
        CommandRoute::AddPremium => {
            let mut parts = args.split_whitespace();
            let Some(target) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
                let _ = msg
                    .respond(panels::html_message(
                        "<blockquote><b>Usage:</b> <code>/add_premium &lt;user_id&gt; [days]</code></blockquote>".to_string(),
                    ))
                    .await;
                return Ok(true);
            };
            let days = parts
                .next()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(30);
            let expiry =
                bson::DateTime::from_chrono(Utc::now() + ChronoDuration::days(days.max(1)));
            ctx.db.set_premium(target, Some(expiry)).await?;
            let _ = msg
                .respond(panels::html_message(format!(
                    "<blockquote>✓ Granted premium to <code>{target}</code> for <code>{days}</code> day(s).</blockquote>"
                )))
                .await;
        }
        CommandRoute::RemovePremium => {
            if let Some(target) = args
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<i64>().ok())
            {
                ctx.db.remove_premium(target).await?;
                let _ = msg
                    .respond(panels::html_message(format!(
                        "<blockquote>✓ Removed premium from <code>{target}</code></blockquote>"
                    )))
                    .await;
            }
        }
        CommandRoute::PremiumList => {
            let users = ctx.db.list_premium_users(50).await?;
            let lines: Vec<String> = users
                .iter()
                .map(|id| format!("• <code>{id}</code>"))
                .collect();
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>💎 Premium Users ({})</b></blockquote>\n<blockquote>{}</blockquote>",
                        users.len(),
                        if lines.is_empty() { "None".to_string() } else { lines.join("\n") }
                    ))
                    .reply_markup(panels::close_msg_buttons()),
                )
                .await;
        }
        CommandRoute::AddFsub => {
            if let Some(cid) = args
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<i64>().ok())
            {
                ctx.db.add_fsub_channel(cid).await?;
                let _ = msg
                    .respond(panels::html_message(format!(
                        "<blockquote>✓ Added ForceSub channel <code>{cid}</code></blockquote>"
                    )))
                    .await;
            }
        }
        CommandRoute::RemFsub => {
            if let Some(cid) = args
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<i64>().ok())
            {
                ctx.db.remove_fsub_channel(cid).await?;
                let _ = msg
                    .respond(panels::html_message(format!(
                        "<blockquote>✓ Removed ForceSub channel <code>{cid}</code></blockquote>"
                    )))
                    .await;
            }
        }
        CommandRoute::FsubList => {
            let chans = ctx.db.fsub_channels().await.unwrap_or_default();
            let lines: Vec<String> = chans
                .iter()
                .map(|id| format!("• <code>{id}</code>"))
                .collect();
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>📢 ForceSub Channels ({})</b></blockquote>\n<blockquote>{}</blockquote>",
                        chans.len(),
                        if lines.is_empty() { "None".to_string() } else { lines.join("\n") }
                    ))
                    .reply_markup(panels::close_msg_buttons()),
                )
                .await;
        }
        CommandRoute::AddToken => {
            let mut parts = args.split_whitespace();
            if let (Some(target), Some(amt)) = (
                parts.next().and_then(|s| s.parse::<i64>().ok()),
                parts.next().and_then(|s| s.parse::<i64>().ok()),
            ) {
                let bal = ctx.db.adjust_tokens(target, amt).await?;
                let _ = msg
                    .respond(panels::html_message(format!(
                        "<blockquote>✓ Updated tokens for <code>{target}</code> -> <code>{bal}</code></blockquote>"
                    )))
                    .await;
            }
        }
        CommandRoute::RemToken => {
            let mut parts = args.split_whitespace();
            if let (Some(target), Some(amt)) = (
                parts.next().and_then(|s| s.parse::<i64>().ok()),
                parts.next().and_then(|s| s.parse::<i64>().ok()),
            ) {
                let bal = ctx.db.adjust_tokens(target, -amt.abs()).await?;
                let _ = msg
                    .respond(panels::html_message(format!(
                        "<blockquote>✓ Updated tokens for <code>{target}</code> -> <code>{bal}</code></blockquote>"
                    )))
                    .await;
            }
        }
        CommandRoute::SetToken => {
            let mut parts = args.split_whitespace();
            if let (Some(target), Some(amt)) = (
                parts.next().and_then(|s| s.parse::<i64>().ok()),
                parts.next().and_then(|s| s.parse::<i64>().ok()),
            ) {
                ctx.db.set_tokens(target, amt).await?;
                let _ = msg
                    .respond(panels::html_message(format!(
                        "<blockquote>✓ Set tokens for <code>{target}</code> to <code>{amt}</code></blockquote>"
                    )))
                    .await;
            }
        }
        CommandRoute::ResetToken => {
            if let Some(target) = args
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<i64>().ok())
            {
                ctx.db.set_tokens(target, ctx.cfg.default_token).await?;
                let _ = msg
                    .respond(panels::html_message(format!(
                        "<blockquote>✓ Reset tokens for <code>{target}</code> to <code>{}</code></blockquote>",
                        ctx.cfg.default_token
                    )))
                    .await;
            }
        }
        CommandRoute::WorkerPooling => {
            let dump_str = if ctx.cfg.dump_channel != 0 {
                ctx.cfg.dump_channel.to_string()
            } else {
                "Not set".to_string()
            };
            let kb = ReplyMarkup::from_buttons(&[vec![
                Button::data("🔄 Refresh", b"pool:refresh".to_vec()),
                Button::data("✘ Close", b"close_msg".to_vec()),
            ]]);
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>⚡ ᴡᴏʀᴋᴇʀ ᴘᴏᴏʟɪɴɢ</b></blockquote>\n\
                         <blockquote>\
                         • <b>Active MTProto Workers:</b> <code>{}</code>\n\
                         • <b>Inflight / Worker:</b> <code>{}</code>\n\
                         • <b>Upload Workers:</b> <code>{}</code>\n\
                         • <b>4GB Companion:</b> <code>{}</code>\n\
                         • <b>Dump Channel:</b> <code>{dump_str}</code>\
                         </blockquote>",
                        ctx.workers.len(),
                        ctx.cfg.dl_inflight_per_worker,
                        ctx.cfg.upload_workers,
                        if ctx.companion.is_some() {
                            "Connected"
                        } else {
                            "Not configured"
                        }
                    ))
                    .reply_markup(kb),
                )
                .await;
        }
        CommandRoute::StringSession => {
            let status = if ctx.companion.is_some() {
                "Connected (4 GB Companion Active)"
            } else {
                "Not set"
            };
            let kb = ReplyMarkup::from_buttons(&[
                vec![
                    Button::data("✏️ Set Session", b"ss:set".to_vec()),
                    Button::data("🗑 Clear Session", b"ss:clear".to_vec()),
                ],
                vec![Button::data("✘ Close", b"close_msg".to_vec())],
            ]);
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>🔑 sᴛʀɪɴɢ sᴇssɪᴏɴ</b></blockquote>\n\
                         <blockquote>• <b>Status:</b> <code>{status}</code>\n\
                         • Stored in <code>global_settings.USER_SESSION_STRING</code> (or env). Restart after updating.</blockquote>"
                    ))
                    .reply_markup(kb),
                )
                .await;
        }
        CommandRoute::AutoDel => {
            let enabled = ctx.db.get_variable("autodel_enabled", "false").await.unwrap_or_default() == "true";
            let mins = ctx.db.get_variable("autodel_minutes", "10").await.unwrap_or_else(|_| "10".to_string());
            let kb = ReplyMarkup::from_buttons(&[
                vec![
                    Button::data(
                        if enabled { "🔴 Disable" } else { "🟢 Enable" },
                        b"autodel:toggle".to_vec(),
                    ),
                    Button::data(format!("⏱ {mins}m"), b"autodel:timer".to_vec()),
                ],
                vec![Button::data("✘ Close", b"close_msg".to_vec())],
            ]);
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>🧹 ᴀᴜᴛᴏ-ᴅᴇʟᴇᴛᴇ</b></blockquote>\n\
                         <blockquote>• <b>Status:</b> <code>{}</code>\n• <b>Delay:</b> <code>{mins} min</code></blockquote>",
                        if enabled { "Enabled" } else { "Disabled" }
                    ))
                    .reply_markup(kb),
                )
                .await;
        }
        CommandRoute::ReqFsub => {
            let cur = ctx.db.get_variable("req_fsub", "false").await.unwrap_or_default() == "true";
            let next = !cur;
            ctx.db
                .set_variable("req_fsub", if next { "true" } else { "false" })
                .await?;
            let _ = msg
                .respond(panels::html_message(format!(
                    "<blockquote>✓ <b>Request ForceSub:</b> <code>{}</code></blockquote>",
                    if next { "Enabled" } else { "Disabled" }
                )))
                .await;
        }
        CommandRoute::CheckChannels => {
            let fsub = ctx.db.fsub_channels().await.unwrap_or_default();
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>📡 ᴄʜᴀɴɴᴇʟ ᴄᴏɴꜰɪɢ</b></blockquote>\n\
                         <blockquote>\
                         • <b>Log Channel:</b> <code>{}</code>\n\
                         • <b>Error Channel:</b> <code>{}</code>\n\
                         • <b>Dump Channel:</b> <code>{}</code>\n\
                         • <b>ForceSub Channels:</b> <code>{}</code>\
                         </blockquote>",
                        ctx.cfg.log_channel,
                        ctx.cfg.error_log_channel,
                        ctx.cfg.dump_channel,
                        fsub.len()
                    ))
                    .reply_markup(panels::close_msg_buttons()),
                )
                .await;
        }
        CommandRoute::Shortener | CommandRoute::GenToken => {
            let token_id = uuid::Uuid::new_v4().simple().to_string();
            let gw = crate::web::antibypass::AntiBypassEngine::new(&ctx.cfg.anti_bypass_secret);
            let url = if let Ok(tok) = gw.generate_token(user_id, &token_id, &ctx.cfg.anti_bypass_web_url, 3600, 1000) {
                format!("{}/verify?token={tok}", ctx.cfg.anti_bypass_web_url)
            } else {
                ctx.cfg.anti_bypass_web_url.clone()
            };
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>🔗 ᴛᴏᴋᴇɴ / sʜᴏʀᴛᴇɴᴇʀ</b></blockquote>\n\
                         <blockquote>• <b>Anti-Bypass:</b> <code>{}</code>\n• <b>Sample Verify URL:</b> <code>{}</code></blockquote>",
                        if ctx.cfg.anti_bypass_enabled { "Enabled" } else { "Disabled" },
                        panels::html_escape(&url)
                    ))
                    .reply_markup(panels::close_msg_buttons()),
                )
                .await;
        }
        CommandRoute::Broadcast => {
            let Ok(Some(replied)) = msg.get_reply().await else {
                let _ = msg
                    .respond(panels::html_message(
                        "<blockquote><b>Usage:</b> Reply to a message with <code>/broadcast</code>.</blockquote>".to_string(),
                    ))
                    .await;
                return Ok(true);
            };
            let text_to_send = replied.text().trim().to_string();
            if text_to_send.is_empty() {
                let _ = msg
                    .respond(panels::html_message(
                        "<blockquote>⚠️ Replied message has no text to broadcast.</blockquote>".to_string(),
                    ))
                    .await;
                return Ok(true);
            }
            let status = msg
                .respond(panels::html_message(
                    "<blockquote>📣 <b>Broadcast started...</b></blockquote>".to_string(),
                ))
                .await?;
            let ctx_b = ctx.clone();
            tokio::spawn(async move {
                let col = ctx_b.db.collection::<bson::Document>(crate::db::COL_USERS);
                let mut sent = 0_u64;
                let mut failed = 0_u64;
                if let Ok(mut cur) = col.find(bson::doc! {}).await {
                    while cur.advance().await.unwrap_or(false) {
                        if let Ok(d) = cur.deserialize_current()
                            && let Some(uid) = d
                                .get("_id")
                                .and_then(|b| b.as_i64().or_else(|| b.as_i32().map(i64::from)))
                        {
                            let pref = grammers_session::types::PeerRef {
                                id: grammers_session::types::PeerId::user(uid).unwrap(),
                                auth: grammers_session::types::PeerAuth::default(),
                            };
                            if ctx_b
                                .primary
                                .send_message(pref, panels::html_message(text_to_send.clone()))
                                .await
                                .is_ok()
                            {
                                sent += 1;
                            } else {
                                failed += 1;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                        }
                    }
                }
                let _ = status
                    .edit(panels::html_message(format!(
                        "<blockquote>✓ <b>Broadcast complete</b>\n• Sent: <code>{sent}</code>\n• Failed: <code>{failed}</code></blockquote>"
                    )))
                    .await;
            });
        }
        CommandRoute::Jobs => {
            let mut lines = Vec::new();
            for entry in ctx.active_jobs.iter().take(15) {
                let j = entry.value();
                let phase = *j.phase.lock().unwrap();
                lines.push(format!(
                    "• <code>{}</code> ({phase}) — <code>{}</code> ({}s)",
                    j.user_id,
                    panels::html_escape(&j.file_name),
                    j.started_at.elapsed().as_secs()
                ));
            }
            let body = if lines.is_empty() {
                "<blockquote><b>⚙ ᴀᴄᴛɪᴠᴇ ᴊᴏʙs (0):</b> <i>None</i></blockquote>".to_string()
            } else {
                format!(
                    "<blockquote><b>⚙ ᴀᴄᴛɪᴠᴇ ᴊᴏʙs ({})</b></blockquote>\n<blockquote>{}</blockquote>",
                    ctx.active_jobs.len(),
                    lines.join("\n")
                )
            };
            let _ = msg
                .respond(panels::html_message(body).reply_markup(panels::close_msg_buttons()))
                .await;
        }
        CommandRoute::Restart => {
            let kb = ReplyMarkup::from_buttons(&[vec![
                Button::data("✓ Confirm Restart", b"sys_restart_confirm".to_vec()),
                Button::data("✘ Cancel", b"sys_restart_cancel".to_vec()),
            ]]);
            let _ = msg
                .respond(
                    panels::html_message(
                        "<blockquote><b>⚠️ Confirm process restart?</b></blockquote>".to_string(),
                    )
                    .reply_markup(kb),
                )
                .await;
        }
        _ => return Ok(false),
    }

    Ok(true)
}

pub async fn handle_admin_callback(
    ctx: &BotContext,
    query: &CallbackQuery,
    user_id: i64,
    data: &str,
) -> Result<bool> {
    if !ctx.access.is_admin(user_id).await {
        let _ = query.answer().alert("Admins only.").send().await;
        return Ok(true);
    }
    match data {
        "sys_restart_cancel" => {
            let _ = query.answer().text("Restart cancelled").send().await;
            if let Ok(m) = query.load_message().await {
                let _ = m.delete().await;
            }
            Ok(true)
        }
        "sys_restart_confirm" => {
            let _ = query
                .answer()
                .text("Shutting down for Koyeb restart...")
                .send()
                .await;
            std::process::exit(0);
        }
        "pool:refresh" => {
            let dump_str = if ctx.cfg.dump_channel != 0 {
                ctx.cfg.dump_channel.to_string()
            } else {
                "Not set".to_string()
            };
            let kb = ReplyMarkup::from_buttons(&[vec![
                Button::data("🔄 Refresh", b"pool:refresh".to_vec()),
                Button::data("✘ Close", b"close_msg".to_vec()),
            ]]);
            let _ = query
                .answer()
                .edit(
                    panels::html_message(format!(
                        "<blockquote><b>⚡ ᴡᴏʀᴋᴇʀ ᴘᴏᴏʟɪɴɢ</b></blockquote>\n\
                         <blockquote>\
                         • <b>Active MTProto Workers:</b> <code>{}</code>\n\
                         • <b>Inflight / Worker:</b> <code>{}</code>\n\
                         • <b>Upload Workers:</b> <code>{}</code>\n\
                         • <b>4GB Companion:</b> <code>{}</code>\n\
                         • <b>Dump Channel:</b> <code>{dump_str}</code>\
                         </blockquote>",
                        ctx.workers.len(),
                        ctx.cfg.dl_inflight_per_worker,
                        ctx.cfg.upload_workers,
                        if ctx.companion.is_some() {
                            "Connected"
                        } else {
                            "Not configured"
                        }
                    ))
                    .reply_markup(kb),
                )
                .await;
            Ok(true)
        }
        "autodel:toggle" => {
            let cur = ctx.db.get_variable("autodel_enabled", "false").await.unwrap_or_default() == "true";
            let next = !cur;
            let _ = ctx.db.set_variable("autodel_enabled", if next { "true" } else { "false" }).await;
            let mins = ctx.db.get_variable("autodel_minutes", "10").await.unwrap_or_else(|_| "10".to_string());
            let kb = ReplyMarkup::from_buttons(&[
                vec![
                    Button::data(if next { "🔴 Disable" } else { "🟢 Enable" }, b"autodel:toggle".to_vec()),
                    Button::data(format!("⏱ {mins}m"), b"autodel:timer".to_vec()),
                ],
                vec![Button::data("✘ Close", b"close_msg".to_vec())],
            ]);
            let _ = query
                .answer()
                .edit(
                    panels::html_message(format!(
                        "<blockquote><b>🧹 ᴀᴜᴛᴏ-ᴅᴇʟᴇᴛᴇ</b></blockquote>\n\
                         <blockquote>• <b>Status:</b> <code>{}</code>\n• <b>Delay:</b> <code>{mins} min</code></blockquote>",
                        if next { "Enabled" } else { "Disabled" }
                    ))
                    .reply_markup(kb),
                )
                .await;
            Ok(true)
        }
        "autodel:timer" => {
            let cur = ctx.db.get_variable("autodel_minutes", "10").await.unwrap_or_else(|_| "10".to_string());
            let next = match cur.as_str() {
                "5" => "10",
                "10" => "30",
                "30" => "60",
                _ => "5",
            };
            let _ = ctx.db.set_variable("autodel_minutes", next).await;
            let enabled = ctx.db.get_variable("autodel_enabled", "false").await.unwrap_or_default() == "true";
            let kb = ReplyMarkup::from_buttons(&[
                vec![
                    Button::data(if enabled { "🔴 Disable" } else { "🟢 Enable" }, b"autodel:toggle".to_vec()),
                    Button::data(format!("⏱ {next}m"), b"autodel:timer".to_vec()),
                ],
                vec![Button::data("✘ Close", b"close_msg".to_vec())],
            ]);
            let _ = query
                .answer()
                .edit(
                    panels::html_message(format!(
                        "<blockquote><b>🧹 ᴀᴜᴛᴏ-ᴅᴇʟᴇᴛᴇ</b></blockquote>\n\
                         <blockquote>• <b>Status:</b> <code>{}</code>\n• <b>Delay:</b> <code>{next} min</code></blockquote>",
                        if enabled { "Enabled" } else { "Disabled" }
                    ))
                    .reply_markup(kb),
                )
                .await;
            Ok(true)
        }
        "ss:clear" => {
            let _ = ctx.db.set_variable("USER_SESSION_STRING", "").await;
            let _ = query
                .answer()
                .edit(panels::html_message(
                    "<blockquote>✓ Cleared <code>USER_SESSION_STRING</code> from DB. Restart to apply.</blockquote>".to_string(),
                ))
                .await;
            Ok(true)
        }
        "ss:set" => {
            let _ = query.answer().text("Send Pyrogram session string in chat (60s)").send().await;
            let Some(chat_peer) = query.peer_ref().await.ok().flatten() else {
                return Ok(true);
            };
            let ctx_c = ctx.clone();
            tokio::spawn(async move {
                let _ = ctx_c
                    .primary
                    .send_message(
                        chat_peer,
                        panels::html_message(
                            "<blockquote>🔑 Send your Pyrogram <code>USER_SESSION_STRING</code> within 60s:</blockquote>"
                                .to_string(),
                        ),
                    )
                    .await;
                if let Some(input) = ctx_c
                    .listener
                    .wait_for_text(user_id, std::time::Duration::from_secs(60))
                    .await
                {
                    let s = input.text.trim();
                    match crate::telegram::pyro_session::decode_pyrogram_session_string(s) {
                        Ok(dec) => {
                            let _ = ctx_c.db.set_variable("USER_SESSION_STRING", s).await;
                            let _ = ctx_c
                                .primary
                                .send_message(
                                    chat_peer,
                                    panels::html_message(format!(
                                        "<blockquote>✓ Saved valid session for user <code>{}</code> (DC {}). Use /restart to attach 4GB companion.</blockquote>",
                                        dec.user_id, dec.dc_id
                                    )),
                                )
                                .await;
                        }
                        Err(e) => {
                            let _ = ctx_c
                                .primary
                                .send_message(
                                    chat_peer,
                                    panels::html_message(format!(
                                        "<blockquote>✗ Invalid session string: <code>{}</code></blockquote>",
                                        panels::html_escape(&e.to_string())
                                    )),
                                )
                                .await;
                        }
                    }
                }
            });
            Ok(true)
        }
        _ => Ok(false),
    }
}
