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
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>⚡ ᴡᴏʀᴋᴇʀ ᴘᴏᴏʟɪɴɢ</b></blockquote>\n\
                         <blockquote>\
                         • <b>Active MTProto Workers:</b> <code>{}</code>\n\
                         • <b>Inflight / Worker:</b> <code>{}</code>\n\
                         • <b>4GB Companion:</b> <code>{}</code>\
                         </blockquote>",
                        ctx.workers.len(),
                        ctx.cfg.dl_inflight_per_worker,
                        if ctx.companion.is_some() {
                            "Connected"
                        } else {
                            "Not configured"
                        }
                    ))
                    .reply_markup(panels::close_msg_buttons()),
                )
                .await;
        }
        CommandRoute::StringSession => {
            let status = if ctx.companion.is_some() {
                "Connected (4 GB Companion Active)"
            } else {
                "Not set"
            };
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>🔑 sᴛʀɪɴɢ sᴇssɪᴏɴ</b></blockquote>\n\
                         <blockquote>• <b>Status:</b> <code>{status}</code>\n\
                         • Set <code>USER_SESSION_STRING</code> in Koyeb Secrets or MongoDB <code>global_settings</code>.</blockquote>"
                    ))
                    .reply_markup(panels::close_msg_buttons()),
                )
                .await;
        }
        CommandRoute::Jobs => {
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>⚙ ᴀᴄᴛɪᴠᴇ ᴊᴏʙs:</b> <code>{}</code></blockquote>",
                        ctx.active_jobs.len()
                    ))
                    .reply_markup(panels::close_msg_buttons()),
                )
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
        _ => Ok(false),
    }
}
