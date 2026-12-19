pub mod admin;
pub mod features;
pub mod panels;
pub mod rename_pipeline;

use anyhow::Result;
use bson::doc;
use dashmap::DashMap;
use grammers_client::Client;
use grammers_client::message::{Button, ReplyMarkup};
use grammers_client::update::{CallbackQuery, Message, Update};
use grammers_session::types::{PeerKind, PeerRef};
use grammers_session::updates::UpdatesLike;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio::sync::mpsc::Receiver;
use tokio::task::JoinSet;
use tracing::{debug, error, info, warn};

use crate::config::AppConfig;
use crate::db::Database;
use crate::media::MediaRunner;
use crate::telegram::TelegramCluster;
use crate::telegram::access::{AccessController, AccessDecision};
use crate::telegram::listener::PromptInput;
use crate::telegram::router::{CallbackRoute, CommandRoute, parse_command};

/// Active transfer handle supporting instant user cancellation and on-demand progress refresh.
#[derive(Clone)]
pub struct ActiveJob {
    pub job_id: String,
    pub user_id: i64,
    pub file_name: String,
    pub cancel_flag: Arc<AtomicBool>,
    pub started_at: Instant,
    pub phase: Arc<std::sync::Mutex<&'static str>>,
    pub done_bytes: Arc<AtomicU64>,
    pub total_bytes: Arc<AtomicU64>,
    pub phase_started_at: Arc<std::sync::Mutex<Instant>>,
}

/// Shared runtime state injected into all Telegram command, callback, and media handlers.
#[derive(Clone)]
pub struct BotContext {
    pub cfg: AppConfig,
    pub db: Database,
    pub access: Arc<AccessController>,
    pub primary: Arc<Client>,
    pub upload_pool: Vec<Arc<Client>>,
    pub workers: Vec<Arc<Client>>,
    pub companion: Option<Arc<Client>>,
    pub listener: Arc<crate::telegram::listener::InputListener>,
    pub upload_cache: Arc<crate::telegram::uploader::UploadArtifactCache>,
    pub home_dc_id: i32,
    pub media_runner: MediaRunner,
    pub start_time: Instant,
    pub active_jobs: Arc<DashMap<String, ActiveJob>>,
    pub transfer_sem: Arc<Semaphore>,
    pub user_sems: Arc<DashMap<i64, Arc<Semaphore>>>,
    pub dump_peer: Arc<tokio::sync::RwLock<Option<PeerRef>>>,
}

impl BotContext {
    pub fn from_cluster(
        cfg: AppConfig,
        db: Database,
        access: Arc<AccessController>,
        cluster: &TelegramCluster,
    ) -> Self {
        let max_transfers = cfg.max_concurrent_downloads.max(1);
        let media_runner = MediaRunner::new(cfg.profile.ffmpeg_max_processes);
        Self {
            cfg,
            db,
            access,
            primary: Arc::clone(&cluster.primary),
            upload_pool: cluster.upload_pool.clone(),
            workers: cluster.workers.clone(),
            companion: cluster.companion.clone(),
            listener: Arc::clone(&cluster.listener),
            upload_cache: Arc::clone(&cluster.upload_cache),
            home_dc_id: cluster.home_dc_id,
            media_runner,
            start_time: Instant::now(),
            active_jobs: Arc::new(DashMap::new()),
            transfer_sem: Arc::new(Semaphore::new(max_transfers)),
            user_sems: Arc::new(DashMap::new()),
            dump_peer: Arc::new(tokio::sync::RwLock::new(None)),
        }
    }

    pub fn uptime_hms(&self) -> String {
        let secs = self.start_time.elapsed().as_secs();
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        let s = secs % 60;
        format!("{h:02}:{m:02}:{s:02}")
    }

    pub fn cancel_user_jobs(&self, user_id: i64, job_prefix: Option<&str>) -> usize {
        let mut count = 0_usize;
        for entry in self.active_jobs.iter() {
            let matches_user = entry.value().user_id == user_id;
            let matches_prefix = job_prefix
                .map(|p| entry.key().starts_with(p) || entry.value().job_id == p)
                .unwrap_or(true);
            if matches_user && matches_prefix {
                entry.value().cancel_flag.store(true, Ordering::Relaxed);
                count += 1;
            }
        }
        count
    }

    pub fn active_jobs_for_user(&self, user_id: i64) -> Vec<ActiveJob> {
        self.active_jobs
            .iter()
            .filter(|e| e.value().user_id == user_id)
            .map(|e| e.value().clone())
            .collect()
    }
}

async fn wait_shutdown(rx: &mut tokio::sync::watch::Receiver<bool>) {
    let _ = rx.wait_for(|v| *v).await;
}

/// Runs the bounded-concurrency MTProto update loop until `shutdown_rx` turns `true`.
pub async fn run_update_loop(
    ctx: BotContext,
    updates_rx: Receiver<UpdatesLike>,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let mut updates = ctx
        .primary
        .stream_updates(updates_rx, TelegramCluster::update_stream_config())
        .await
        .map_err(|e| anyhow::anyhow!("stream_updates init failed: {e}"))?;

    let dispatch_sem = Arc::new(Semaphore::new(ctx.cfg.profile.workers.clamp(64, 256)));
    let mut tasks = JoinSet::new();

    info!("MTProto update loop online");
    loop {
        while tasks.try_join_next().is_some() {}

        tokio::select! {
            _ = wait_shutdown(&mut shutdown_rx) => {
                info!("Update loop received shutdown signal; draining active handlers");
                break;
            }
            next = updates.next() => {
                match next {
                    Ok(update) => {
                        let Ok(permit) = Arc::clone(&dispatch_sem).try_acquire_owned() else {
                            warn!("Update dispatch saturated; dropping excess burst update to protect RAM");
                            continue;
                        };
                        let ctx_clone = ctx.clone();
                        tasks.spawn(async move {
                            let _permit = permit;
                            if let Err(err) = dispatch_update(ctx_clone, update).await {
                                debug!(error = %err, "Update handler returned error");
                            }
                        });
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        if msg.contains("closed") || msg.contains("dropped") {
                            error!(error = %err, "MTProto updates channel closed; terminating update loop");
                            return Err(anyhow::anyhow!("MTProto updates channel closed: {err}"));
                        }
                        error!(error = %err, "Error receiving MTProto update; backing off briefly");
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                }
            }
        }
    }

    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    Ok(())
}

pub async fn dispatch_update(ctx: BotContext, update: Update) -> Result<()> {
    match update {
        Update::NewMessage(msg) if !msg.outgoing() => handle_new_message(ctx, msg).await,
        Update::CallbackQuery(query) => handle_callback_query(ctx, query).await,
        _ => Ok(()),
    }
}

async fn handle_new_message(ctx: BotContext, msg: Message) -> Result<()> {
    let Some(sender_id) = msg.sender_id().and_then(|p| p.bare_id()) else {
        return Ok(());
    };
    let Some(chat_id) = msg.peer_id().bare_id() else {
        return Ok(());
    };
    if ctx.cfg.dump_channel != 0 {
        let bare_dump = (-ctx.cfg.dump_channel).checked_sub(1_000_000_000_000).unwrap_or(ctx.cfg.dump_channel);
        if chat_id == bare_dump || chat_id == ctx.cfg.dump_channel {
            if let Ok(Some(pref)) = msg.peer_ref().await {
                *ctx.dump_peer.write().await = Some(pref);
            }
        }
    }
    let is_private = msg.peer_id().kind() == PeerKind::User;
    let text = msg.text().trim();

    // 1. Deliver to any active interactive prompt waiter (`InputListener`, replaces pyromod)
    if is_private
        && !text.is_empty()
        && !text.starts_with('/')
        && ctx.listener.try_deliver(PromptInput {
            user_id: sender_id,
            chat_id,
            message_id: msg.id(),
            text: text.to_string(),
            is_cancelled: false,
        })
    {
        return Ok(());
    }

    // 2. Command dispatch
    if let Some(cmd) = parse_command(text) {
        if let Some(route) = CommandRoute::resolve(cmd.name) {
            let args_owned = cmd.args.to_string();
            return handle_command(ctx, msg, sender_id, is_private, route, &args_owned).await;
        }
        return Ok(());
    }

    // 3. Private media intake -> AutoRename pipeline
    if is_private && msg.media().is_some() {
        return rename_pipeline::handle_media_intake(ctx, msg, sender_id, chat_id).await;
    }

    Ok(())
}

async fn handle_command(
    ctx: BotContext,
    msg: Message,
    user_id: i64,
    is_private: bool,
    route: CommandRoute,
    args: &str,
) -> Result<()> {
    let (sender_username, sender_name) = match msg.sender() {
        Some(grammers_client::peer::Peer::User(u)) => (
            u.username().unwrap_or("").to_string(),
            u.first_name().unwrap_or("").to_string(),
        ),
        _ => (String::new(), String::new()),
    };
    let user_doc = ctx
        .db
        .ensure_user(user_id, &sender_username, &sender_name)
        .await
        .ok();
    let decision = ctx
        .access
        .evaluate_user(user_id, user_doc.as_ref(), 30, true)
        .await;
    if decision != AccessDecision::Allow {
        let notice = match decision {
            AccessDecision::DenyMaintenance => {
                "<b>Bot is currently under maintenance.</b>".to_string()
            }
            AccessDecision::DenyAdminOnly => {
                "<b>Bot is in Admin-Only mode.</b>".to_string()
            }
            AccessDecision::DenyBanned { reason } => format!(
                "<b>You are banned.</b> Reason: <code>{}</code>",
                panels::html_escape(&reason)
            ),
            AccessDecision::DenyRateLimited => {
                "<b>Rate limit exceeded. Please slow down.</b>".to_string()
            }
            AccessDecision::DenyForceSub => {
                "<b>Please join the required channels first.</b>".to_string()
            }
            AccessDecision::Allow => String::new(),
        };
        if !notice.is_empty() {
            let _ = msg.respond(panels::html_message(notice)).await;
        }
        return Ok(());
    }
    let decision = ctx
        .access
        .evaluate_user(user_id, user_doc.as_ref(), 20, true)
        .await;
    if decision != AccessDecision::Allow && route != CommandRoute::Ping {
        let notice = match decision {
            AccessDecision::DenyMaintenance => {
                "<b>Bot is currently under maintenance.</b>".to_string()
            }
            AccessDecision::DenyBanned { reason } => {
                format!(
                    "<b>You are banned.</b> Reason: <code>{}</code>",
                    panels::html_escape(&reason)
                )
            }
            AccessDecision::DenyRateLimited => {
                "<b>Rate limit exceeded. Please slow down.</b>".to_string()
            }
            AccessDecision::DenyForceSub => {
                "<b>Please join the required channels first.</b>".to_string()
            }
            AccessDecision::DenyAdminOnly | AccessDecision::Allow => String::new(),
        };
        if !notice.is_empty() {
            let _ = msg.respond(panels::html_message(notice)).await;
        }
        return Ok(());
    }

    match route {
        CommandRoute::Start => {
            let mention = format!("<a href=\"tg://user?id={user_id}\">User</a>");
            panels::respond_with_optional_photo(
                &msg,
                panels::start_text(&mention),
                &ctx.cfg.start_pic,
                Some(panels::start_buttons(&ctx.cfg)),
            )
            .await;
        }
        CommandRoute::Ping => {
            let t0 = Instant::now();
            let sent = msg
                .respond(panels::html_message("<code>Pinging...</code>".to_string()))
                .await?;
            let rtt_ms = t0.elapsed().as_millis();
            let _ = sent
                .edit(panels::html_message(format!(
                    "<blockquote><b>🏓 ᴘᴏɴɢ!</b></blockquote>\n\
                     <blockquote>• <b>RTT:</b> <code>{rtt_ms} ms</code>\n\
                     • <b>Uptime:</b> <code>{}</code>\n\
                     • <b>Engine:</b> <code>Rust / grammers 0.12</code></blockquote>",
                    ctx.uptime_hms()
                )))
                .await;
        }
        CommandRoute::TransferDiag | CommandRoute::TransferBench => {
            let _ = msg
                .respond(panels::html_message(format!(
                    "<blockquote><b>📊 ᴛʀᴀɴsғᴇʀ ᴅɪᴀɢɴᴏsᴛɪᴄs</b></blockquote>\n\
                     <blockquote>\
                     • <b>RAM Tier:</b> <code>{}</code> ({} MB)\n\
                     • <b>Worker Bots:</b> <code>{}</code>\n\
                     • <b>4GB Companion:</b> <code>{}</code>\n\
                     • <b>Global DL Workers:</b> <code>{}</code>\n\
                     • <b>Upload Workers:</b> <code>{}</code>\n\
                     • <b>Active Jobs:</b> <code>{}</code>\
                     </blockquote>",
                    ctx.cfg.profile.tier.as_str(),
                    ctx.cfg.profile.detected_ram_mb,
                    ctx.workers.len(),
                    if ctx.companion.is_some() {
                        "Enabled"
                    } else {
                        "Disabled"
                    },
                    ctx.cfg.dl_global_workers,
                    ctx.cfg.upload_workers,
                    ctx.active_jobs.len()
                )))
                .await;
        }
        CommandRoute::Mode => {
            let current = user_doc
                .as_ref()
                .map(|u| u.rename_mode.as_str())
                .unwrap_or("auto");
            let (text, kb) = panels::mode_panel(user_id, current);
            let _ = msg
                .respond(panels::html_message(text).reply_markup(kb))
                .await;
        }
        CommandRoute::AdminMode => {
            if !ctx.access.is_admin(user_id).await {
                return Ok(());
            }
            let is_on = ctx.access.is_admin_mode().await;
            let (text, kb) = panels::admin_mode_panel(is_on);
            let _ = msg
                .respond(panels::html_message(text).reply_markup(kb))
                .await;
        }
        CommandRoute::Queue => {
            let jobs = ctx.active_jobs_for_user(user_id);
            let body = if jobs.is_empty() {
                "<blockquote><i>No active jobs in your queue.</i></blockquote>".to_string()
            } else {
                let lines: Vec<String> = jobs
                    .iter()
                    .enumerate()
                    .map(|(i, j)| {
                        format!(
                            "{}. <code>{}</code> ({}s)",
                            i + 1,
                            panels::html_escape(&j.file_name),
                            j.started_at.elapsed().as_secs()
                        )
                    })
                    .collect();
                format!(
                    "<blockquote><b>📥 ʏᴏᴜʀ ᴀᴄᴛɪᴠᴇ ǫᴜᴇᴜᴇ ({})</b></blockquote>\n<blockquote>{}</blockquote>",
                    jobs.len(),
                    lines.join("\n")
                )
            };
            let _ = msg
                .respond(panels::html_message(body).reply_markup(panels::close_msg_buttons()))
                .await;
        }
        CommandRoute::Cancel => {
            let cancelled =
                ctx.cancel_user_jobs(user_id, if args.is_empty() { None } else { Some(args) });
            let reply = if cancelled > 0 {
                format!("<blockquote>✓ Cancelled <b>{cancelled}</b> active task(s).</blockquote>")
            } else {
                "<blockquote><i>No matching active task found to cancel.</i></blockquote>"
                    .to_string()
            };
            let _ = msg.respond(panels::html_message(reply)).await;
        }
        CommandRoute::UserInfo => {
            if let Some(u) = user_doc.as_ref() {
                let is_admin = ctx.access.is_admin(user_id).await;
                let is_prem = AccessController::is_premium_active(u);
                panels::respond_with_optional_photo(
                    &msg,
                    panels::user_info_text(u, is_admin, is_prem),
                    &ctx.cfg.userinfo_pic,
                    Some(panels::close_msg_buttons()),
                )
                .await;
            }
        }
        CommandRoute::TokenBalance => {
            let bal = user_doc.as_ref().map(|u| u.token).unwrap_or(0);
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>🎟 ᴛᴏᴋᴇɴ ʙᴀʟᴀɴᴄᴇ:</b> <code>{bal}</code></blockquote>"
                    ))
                    .reply_markup(panels::close_msg_buttons()),
                )
                .await;
        }
        CommandRoute::Format => {
            if args.is_empty() {
                let _ = msg
                    .respond(panels::html_message(
                        "<blockquote><b>Usage:</b> <code>/format {title} S{season}E{episode} [{quality}]</code></blockquote>".to_string(),
                    ))
                    .await;
            } else {
                let col = ctx.db.collection::<bson::Document>(crate::db::COL_USERS);
                let _ = col
                    .update_one(
                        doc! { "_id": user_id },
                        doc! { "$set": { "format_template": args } },
                    )
                    .await;
                let _ = msg
                    .respond(panels::html_message(format!(
                        "<blockquote>✓ <b>Format saved:</b> <code>{}</code></blockquote>",
                        panels::html_escape(args)
                    )))
                    .await;
            }
        }
        CommandRoute::ViewFormat => {
            let fmt = user_doc
                .as_ref()
                .and_then(|u| u.format_template.as_deref())
                .unwrap_or("Not set");
            let kb = ReplyMarkup::from_buttons(&[vec![Button::data(
                "🗑 Delete Format",
                format!("del_fmt_btn:{user_id}").into_bytes(),
            )]]);
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>📄 Current Format:</b> <code>{}</code></blockquote>",
                        panels::html_escape(fmt)
                    ))
                    .reply_markup(kb),
                )
                .await;
        }
        CommandRoute::DelFormat => {
            let col = ctx.db.collection::<bson::Document>(crate::db::COL_USERS);
            let _ = col
                .update_one(
                    doc! { "_id": user_id },
                    doc! { "$set": { "format_template": bson::Bson::Null } },
                )
                .await;
            let _ = msg
                .respond(panels::html_message(
                    "<blockquote>✓ Format cleared.</blockquote>".to_string(),
                ))
                .await;
        }
        CommandRoute::SetMedia => {
            let kb = ReplyMarkup::from_buttons(&[
                vec![
                    Button::data("Document", b"setmedia_document".to_vec()),
                    Button::data("Video", b"setmedia_video".to_vec()),
                ],
                vec![Button::data("✘ Close", b"close_msg".to_vec())],
            ]);
            let _ = msg
                .respond(
                    panels::html_message(
                        "<blockquote><b>Select upload media type:</b></blockquote>".to_string(),
                    )
                    .reply_markup(kb),
                )
                .await;
        }
        CommandRoute::Stats | CommandRoute::Metrics => {
            if !ctx.access.is_admin(user_id).await {
                return Ok(());
            }
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>📈 sʏsᴛᴇᴍ sᴛᴀᴛs</b></blockquote>\n\
                         <blockquote>\
                         • <b>Uptime:</b> <code>{}</code>\n\
                         • <b>Active Jobs:</b> <code>{}</code>\n\
                         • <b>RAM Tier:</b> <code>{}</code> ({} MB)\n\
                         • <b>MTProto Workers:</b> <code>{}</code>\
                         </blockquote>",
                        ctx.uptime_hms(),
                        ctx.active_jobs.len(),
                        ctx.cfg.profile.tier.as_str(),
                        ctx.cfg.profile.detected_ram_mb,
                        ctx.workers.len()
                    ))
                    .reply_markup(panels::close_msg_buttons()),
                )
                .await;
        }
        _ => {
            if admin::dispatch_admin_command(&ctx, &msg, user_id, route, args).await? {
                return Ok(());
            }
            if features::dispatch_feature_command(
                &ctx,
                &msg,
                user_id,
                user_doc.as_ref(),
                route,
                args,
            )
            .await?
            {
                return Ok(());
            }
            if is_private {
                let _ = msg
                    .respond(panels::html_message(
                        "<blockquote><i>Command acknowledged. Send a file or use /mode, /format, /userinfo, /queue.</i></blockquote>".to_string(),
                    ))
                    .await;
            }
        }
    }

    Ok(())
}

async fn handle_callback_query(ctx: BotContext, query: CallbackQuery) -> Result<()> {
    let data = std::str::from_utf8(query.data()).unwrap_or("");
    let Some(user_id) = query.sender_id().bare_id() else {
        let _ = query.answer().send().await;
        return Ok(());
    };
    let is_private = query.peer_id().kind() == PeerKind::User;

    let Some(route) = CallbackRoute::resolve(data) else {
        let _ = query.answer().send().await;
        return Ok(());
    };

    match route {
        CallbackRoute::Home => {
            let mention = format!("<a href=\"tg://user?id={user_id}\">User</a>");
            let im = panels::html_message(panels::start_text(&mention))
                .photo_url(&ctx.cfg.start_pic)
                .reply_markup(panels::start_buttons(&ctx.cfg));
            let _ = query.answer().edit(im).await;
        }
        CallbackRoute::About => {
            let im = panels::html_message(panels::about_text(&ctx.cfg))
                .photo_url(&ctx.cfg.about_pic)
                .reply_markup(panels::back_close_buttons());
            let _ = query.answer().edit(im).await;
        }
        CallbackRoute::PremiumX => {
            let im =
                panels::html_message("<blockquote><b>Pʀᴇᴍɪᴜᴍ Pʟᴀɴs</b></blockquote>".to_string())
                    .reply_markup(panels::back_close_buttons());
            let _ = query.answer().edit(im).await;
        }
        CallbackRoute::Close => {
            let _ = query.answer().send().await;
            if let Ok(m) = query.load_message().await {
                let _ = m.delete().await;
            }
        }
        CallbackRoute::CloseMsg => {
            let is_admin = ctx.access.is_admin(user_id).await;
            if !is_admin && !is_private {
                let _ = query
                    .answer()
                    .alert("🚫 You are not authorized to close this panel.")
                    .send()
                    .await;
                return Ok(());
            }
            let _ = query.answer().send().await;
            if let Ok(m) = query.load_message().await {
                let _ = m.delete().await;
            }
        }
        CallbackRoute::AdminStatusNoop => {
            let _ = query.answer().text("Status indicator").send().await;
        }
        CallbackRoute::AdminModeToggle => {
            if !ctx.access.is_admin(user_id).await {
                let _ = query.answer().alert("Admins only.").send().await;
                return Ok(());
            }
            let next = !ctx.access.is_admin_mode().await;
            ctx.access.set_admin_mode(next).await;
            let (text, kb) = panels::admin_mode_panel(next);
            let _ = query
                .answer()
                .edit(panels::html_message(text).reply_markup(kb))
                .await;
        }
        CallbackRoute::RenameMode => {
            if data.starts_with("rmode:close:") {
                let owner = data
                    .rsplit(':')
                    .next()
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(0);
                if owner != 0 && owner != user_id && !ctx.access.is_admin(user_id).await {
                    let _ = query.answer().alert("Not your panel.").send().await;
                    return Ok(());
                }
                let _ = query.answer().send().await;
                if let Ok(m) = query.load_message().await {
                    let _ = m.delete().await;
                }
            } else if let Some(rest) = data.strip_prefix("rmode:set:") {
                let mut parts = rest.split(':');
                let mode = parts.next().unwrap_or("auto");
                let owner = parts
                    .next()
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(user_id);
                if owner != user_id && !ctx.access.is_admin(user_id).await {
                    let _ = query.answer().alert("Not your panel.").send().await;
                    return Ok(());
                }
                let col = ctx.db.collection::<bson::Document>(crate::db::COL_USERS);
                let _ = col
                    .update_one(
                        doc! { "_id": user_id },
                        doc! { "$set": { "rename_mode": mode } },
                    )
                    .await;
                let (text, kb) = panels::mode_panel(user_id, mode);
                let _ = query
                    .answer()
                    .edit(panels::html_message(text).reply_markup(kb))
                    .await;
            } else {
                let _ = query.answer().send().await;
            }
        }
        CallbackRoute::Format => {
            if let Some(media_type) = data.strip_prefix("setmedia_") {
                let col = ctx.db.collection::<bson::Document>(crate::db::COL_USERS);
                let _ = col
                    .update_one(
                        doc! { "_id": user_id },
                        doc! { "$set": { "media_type": media_type } },
                    )
                    .await;
                let _ = query
                    .answer()
                    .edit(panels::html_message(format!(
                        "<blockquote>✓ Media type set to <code>{}</code></blockquote>",
                        panels::html_escape(media_type)
                    )))
                    .await;
            } else if data.starts_with("del_fmt_btn:") {
                let col = ctx.db.collection::<bson::Document>(crate::db::COL_USERS);
                let _ = col
                    .update_one(
                        doc! { "_id": user_id },
                        doc! { "$set": { "format_template": bson::Bson::Null } },
                    )
                    .await;
                let _ = query
                    .answer()
                    .edit(panels::html_message(
                        "<blockquote>✓ Format deleted.</blockquote>".to_string(),
                    ))
                    .await;
            } else {
                let _ = query.answer().send().await;
            }
        }
        CallbackRoute::RefreshJob => {
            let job_id = data.strip_prefix("refresh_").unwrap_or("");
            if let Some(job) = ctx.active_jobs.get(job_id) {
                if job.user_id != user_id && !ctx.access.is_admin(user_id).await {
                    let _ = query.answer().alert("Not your task.").send().await;
                    return Ok(());
                }
                let phase = *job.phase.lock().unwrap();
                let done = job.done_bytes.load(Ordering::Relaxed);
                let total = job.total_bytes.load(Ordering::Relaxed);
                let elapsed = job
                    .phase_started_at
                    .lock()
                    .unwrap()
                    .elapsed()
                    .as_secs_f64()
                    .max(0.1);
                let html = rename_pipeline::render_progress_html(phase, &job.file_name, done, total, elapsed);
                let _ = query
                    .answer()
                    .edit(
                        panels::html_message(html)
                            .reply_markup(rename_pipeline::job_buttons(&job.job_id)),
                    )
                    .await;
            } else {
                let _ = query
                    .answer()
                    .text("Task already finished or cancelled")
                    .send()
                    .await;
            }
        }
        CallbackRoute::CancelJob => {
            let prefix = data
                .strip_prefix("cancel_")
                .or_else(|| data.strip_prefix("ref_cancel_"));
            let n = ctx.cancel_user_jobs(user_id, prefix);
            let _ = query
                .answer()
                .text(if n > 0 {
                    "Cancellation requested"
                } else {
                    "Task already finished"
                })
                .send()
                .await;
        }
        _ => {
            if admin::handle_admin_callback(&ctx, &query, user_id, data).await? {
                return Ok(());
            }
            if features::handle_feature_callback(&ctx, &query, user_id, data).await? {
                return Ok(());
            }
            let _ = query.answer().send().await;
        }
    }

    Ok(())
}

