pub mod admin;
pub mod features;
pub mod panels;

use anyhow::Result;
use bson::doc;
use dashmap::DashMap;
use grammers_client::Client;
use grammers_client::media::{Attribute, Downloadable, Media};
use grammers_client::message::{Button, ReplyMarkup};
use grammers_client::update::{CallbackQuery, Message, Update};
use grammers_session::types::{PeerAuth, PeerId, PeerKind, PeerRef};
use grammers_session::updates::UpdatesLike;
use grammers_tl_types as tl;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio::sync::mpsc::Receiver;
use tokio::task::JoinSet;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::config::AppConfig;
use crate::db::Database;
use crate::media::MediaRunner;
use crate::media::antinsfw::contains_nsfw;
use crate::media::rename_engine::{apply_template, parse_filename, sanitize_filename};
use crate::telegram::TelegramCluster;
use crate::telegram::access::{AccessController, AccessDecision};
use crate::telegram::downloader::download_mtproto_parallel;
use crate::telegram::listener::PromptInput;
use crate::telegram::router::{CallbackRoute, CommandRoute, parse_command};
use crate::telegram::uploader::{save_file_parallel_pool, select_upload_session};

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
        return handle_media_intake(ctx, msg, sender_id, chat_id).await;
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
                let html = render_progress_html(phase, &job.file_name, done, total, elapsed);
                let _ = query
                    .answer()
                    .edit(
                        panels::html_message(html).reply_markup(job_buttons(&job.job_id)),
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

async fn handle_media_intake(
    ctx: BotContext,
    msg: Message,
    user_id: i64,
    chat_id: i64,
) -> Result<()> {
    let Some(media) = msg.media() else {
        return Ok(());
    };
    if matches!(media, Media::Photo(_)) {
        features::save_user_thumbnail(&ctx, user_id, &media).await?;
        let _ = msg
            .respond(panels::html_message(
                "<blockquote>✓ <b>Custom thumbnail saved!</b> Use /vthumb to view or /delthumb to remove.</blockquote>"
                    .to_string(),
            ))
            .await;
        return Ok(());
    }
    let Some(doc_media) = (match media {
        Media::Document(d) => Some(d),
        _ => None,
    }) else {
        return Ok(());
    };

    let doc_name = doc_media.name().unwrap_or("file.bin").to_string();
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
    let use_caption_source = user_doc
        .as_ref()
        .and_then(|u| u.rename_source.as_deref())
        .is_some_and(|s| s == "caption");
    let orig_name = if use_caption_source && !msg.text().trim().is_empty() {
        msg.text().trim().to_string()
    } else {
        doc_name.clone()
    };

    let file_size = doc_media.size().unwrap_or(0) as u64;
    if file_size == 0 {
        return Ok(());
    }
    let max_limit = if ctx.companion.is_some() {
        crate::telegram::uploader::USER_4GB_LIMIT
    } else {
        crate::telegram::uploader::BOT_2GB_LIMIT
    };
    if file_size > max_limit {
        let limit_gb = if ctx.companion.is_some() {
            "4 GB"
        } else {
            "2 GB"
        };
        let _ = msg
            .respond(panels::html_message(format!(
                "<blockquote>✗ <b>File is too large.</b> The maximum supported file size is {limit_gb}.</blockquote>"
            )))
            .await;
        return Ok(());
    }
    if contains_nsfw(&orig_name) {
        let _ = msg
            .respond(panels::html_message(
                "<blockquote>⚠️ <b>NSFW content detected</b> — rename blocked.</blockquote>"
                    .to_string(),
            ))
            .await;
        return Ok(());
    }

    let is_manual = user_doc
        .as_ref()
        .is_some_and(|u| u.rename_mode.eq_ignore_ascii_case("manual"));
    let mut target_name = if is_manual {
        let _ = msg
            .respond(panels::html_message(format!(
                "<blockquote>✏️ <b>Manual Mode:</b> Send the new filename for <code>{}</code> within 60s:</blockquote>",
                panels::html_escape(&orig_name)
            )))
            .await;
        match ctx.listener.wait_for_text(user_id, Duration::from_secs(60)).await {
            Some(input) if !input.text.trim().is_empty() => {
                let mut candidate = sanitize_filename(input.text.trim());
                if PathBuf::from(&candidate).extension().is_none()
                    && let Some(ext) = PathBuf::from(&doc_name).extension().and_then(|e| e.to_str())
                {
                    candidate.push('.');
                    candidate.push_str(ext);
                }
                candidate
            }
            _ => {
                let _ = msg
                    .respond(panels::html_message(
                        "<blockquote>⌛ Manual rename timed out.</blockquote>".to_string(),
                    ))
                    .await;
                return Ok(());
            }
        }
    } else if let Some(tmpl) = user_doc.as_ref().and_then(|u| u.format_template.as_deref()) {
        apply_template(tmpl, &parse_filename(&orig_name))
    } else {
        sanitize_filename(&orig_name)
    };

    let Some(location) = doc_media.to_raw_input_location() else {
        return Ok(());
    };
    let dc_id = doc_media.dc_id().unwrap_or(ctx.home_dc_id);
    let unique_id = format!("{}", Uuid::new_v4().simple());
    let job_id = ctx
        .db
        .create_job(
            user_id,
            chat_id,
            &unique_id,
            &target_name,
            Some(i64::from(msg.id())),
        )
        .await
        .unwrap_or_else(|_| format!("{user_id}:{unique_id}"));

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let phase_arc = Arc::new(std::sync::Mutex::new("⏳ Queued"));
    let done_arc = Arc::new(AtomicU64::new(0));
    let total_arc = Arc::new(AtomicU64::new(file_size));
    let phase_started_arc = Arc::new(std::sync::Mutex::new(Instant::now()));

    ctx.active_jobs.insert(
        job_id.clone(),
        ActiveJob {
            job_id: job_id.clone(),
            user_id,
            file_name: target_name.clone(),
            cancel_flag: Arc::clone(&cancel_flag),
            started_at: Instant::now(),
            phase: Arc::clone(&phase_arc),
            done_bytes: Arc::clone(&done_arc),
            total_bytes: Arc::clone(&total_arc),
            phase_started_at: Arc::clone(&phase_started_arc),
        },
    );

    let status_msg = msg
        .respond(
            panels::html_message(format!(
                "<blockquote><b>⏳ Queued:</b> <code>{}</code></blockquote>",
                panels::html_escape(&target_name)
            ))
            .reply_markup(job_buttons(&job_id)),
        )
        .await?;

    let dl_done = Arc::clone(&done_arc);
    let dl_total = Arc::clone(&total_arc);
    let ul_done = Arc::clone(&done_arc);
    let ul_total = Arc::clone(&total_arc);

    // Run queued/heavy transfer in a detached task so update dispatch never blocks on transfer_sem.
    let ctx_bg = ctx.clone();
    let msg_bg = msg.clone();
    tokio::spawn(async move {
        let user_sem = ctx_bg
            .user_sems
            .entry(user_id)
            .or_insert_with(|| Arc::new(Semaphore::new(1)))
            .clone();
        let _user_permit = match user_sem.acquire_owned().await {
            Ok(p) => p,
            Err(_) => {
                ctx_bg.active_jobs.remove(&job_id);
                return;
            }
        };
        let _permit = match Arc::clone(&ctx_bg.transfer_sem).acquire_owned().await {
            Ok(p) => p,
            Err(_) => {
                ctx_bg.active_jobs.remove(&job_id);
                return;
            }
        };
        if cancel_flag.load(Ordering::Relaxed) {
            ctx_bg.active_jobs.remove(&job_id);
            let _ = status_msg
                .edit(panels::html_message(
                    "<blockquote>✘ <b>Cancelled</b></blockquote>".to_string(),
                ))
                .await;
            return;
        }
        let tmp_dir = PathBuf::from("downloads").join(format!("rs_{user_id}_{unique_id}"));
        let dest_path = tmp_dir.join(&target_name);
        let ctx = ctx_bg;
        let msg = msg_bg;
    let result = async {
        ctx.db
            .transition_job(&job_id, crate::db::models::JobStatus::Downloading, None)
            .await;
        *phase_arc.lock().unwrap() = "📥 Downloading";
        *phase_started_arc.lock().unwrap() = Instant::now();
        done_arc.store(0, Ordering::Relaxed);
        total_arc.store(file_size, Ordering::Relaxed);
        let _ = status_msg
            .edit(
                panels::html_message(render_progress_html(
                    "📥 Downloading",
                    &target_name,
                    0,
                    file_size,
                    0.1,
                ))
                .reply_markup(job_buttons(&job_id)),
            )
            .await;

        let downloaded = download_mtproto_parallel(
            ctx.workers.clone(),
            location,
            dc_id,
            ctx.home_dc_id,
            file_size,
            &dest_path,
            unique_id.clone(),
            ctx.cfg.dl_inflight_per_worker * ctx.workers.len(),
            Some(Arc::clone(&cancel_flag)),
            move |done, total| {
                dl_done.store(done, Ordering::Relaxed);
                dl_total.store(total, Ordering::Relaxed);
            },
        )
        .await?;

        let mut final_path = downloaded;
        ctx.db
            .transition_job(&job_id, crate::db::models::JobStatus::Processing, None)
            .await;
        let ext = final_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        // 1. Optional PDF / Archive -> CBZ repackaging & page removal (/pdftools)
        let cbz_enabled = user_doc
            .as_ref()
            .and_then(|u| u.metadata_profiles.get("pdf_cbz_convert"))
            .and_then(|b| b.as_bool())
            .unwrap_or(false);
        let rem_spec_opt = user_doc
            .as_ref()
            .and_then(|u| u.metadata_profiles.get("pdf_remove"))
            .and_then(|b| b.as_str());

        if ext == "pdf" && cbz_enabled {
            let extract_dir = tmp_dir.join("pdf_pages");
            if let Ok(mut images) = crate::media::pdf_cbz::pdf_to_images(&final_path, &extract_dir).await {
                if let Some(rem_spec) = rem_spec_opt {
                    let total_pages = images.len() as isize;
                    let mut remove_idx = std::collections::HashSet::new();
                    for tok in rem_spec.split([',', ' ']).filter(|s| !s.is_empty()) {
                        if let Ok(n) = tok.parse::<isize>() {
                            let idx = if n < 0 { total_pages + n } else { n - 1 };
                            if idx >= 0 && idx < total_pages {
                                remove_idx.insert(idx as usize);
                            }
                        }
                    }
                    let mut idx = 0_usize;
                    images.retain(|_| {
                        let keep = !remove_idx.contains(&idx);
                        idx += 1;
                        keep
                    });
                }
                if !images.is_empty() {
                    let stem = PathBuf::from(&target_name)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("document")
                        .to_string();
                    target_name = format!("{stem}.cbz");
                    let out_cbz = tmp_dir.join(&target_name);
                    if let Ok(packed) = crate::media::pdf_cbz::pack_images_to_cbz(images, out_cbz).await {
                        let _ = tokio::fs::remove_file(&final_path).await;
                        final_path = packed;
                    }
                }
            }
        } else if ext == "pdf"
            && let Some(rem_spec) = rem_spec_opt
        {
            let out_pdf = tmp_dir.join(format!("trimmed_{target_name}"));
            if crate::media::pdf_cbz::pdf_remove_pages(&final_path, &out_pdf, rem_spec)
                .await
                .unwrap_or(false)
            {
                let _ = tokio::fs::remove_file(&final_path).await;
                final_path = out_pdf;
            }
        } else if cbz_enabled && matches!(ext.as_str(), "cbz" | "zip" | "cbr" | "rar" | "7z" | "cb7") {
            let extract_dir = tmp_dir.join("cbz_extract");
            if let Ok(mut files) = crate::media::pdf_cbz::extract_archive_safe(&final_path, &extract_dir).await {
                let mut images: Vec<PathBuf> = files
                    .drain(..)
                    .filter(|p| {
                        p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "webp" | "bmp"))
                    })
                    .collect();
                if let Some(rem_spec) = user_doc
                    .as_ref()
                    .and_then(|u| u.metadata_profiles.get("pdf_remove"))
                    .and_then(|b| b.as_str())
                {
                    let total_pages = images.len() as isize;
                    let mut remove_idx = std::collections::HashSet::new();
                    for tok in rem_spec.split([',', ' ']).filter(|s| !s.is_empty()) {
                        if let Ok(n) = tok.parse::<isize>() {
                            let idx = if n < 0 { total_pages + n } else { n - 1 };
                            if idx >= 0 && idx < total_pages {
                                remove_idx.insert(idx as usize);
                            }
                        }
                    }
                    let mut idx = 0_usize;
                    images.retain(|_| {
                        let keep = !remove_idx.contains(&idx);
                        idx += 1;
                        keep
                    });
                }
                if !images.is_empty() {
                    let stem = PathBuf::from(&target_name)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("archive")
                        .to_string();
                    target_name = format!("{stem}.cbz");
                    let out_cbz = tmp_dir.join(&target_name);
                    if let Ok(packed) = crate::media::pdf_cbz::pack_images_to_cbz(images, out_cbz).await {
                        final_path = packed;
                    }
                }
            }
        }

        // 2. Optional FFmpeg stream-copy metadata tagging (/metadata)
        let meta_enabled = user_doc
            .as_ref()
            .and_then(|u| u.metadata_profiles.get("metadata_enabled"))
            .and_then(|b| b.as_bool())
            .unwrap_or(false);
        let is_av = matches!(
            ext.as_str(),
            "mkv" | "mp4" | "mov" | "webm" | "avi" | "m4v" | "mp3" | "m4a" | "flac" | "ogg"
        );
        if meta_enabled && is_av {
            let mut ff_args = vec![
                "-y".to_string(),
                "-i".to_string(),
                final_path.to_string_lossy().to_string(),
                "-map".to_string(),
                "0".to_string(),
                "-c".to_string(),
                "copy".to_string(),
            ];
            let mut has_tag = false;
            if let Some(profiles) = user_doc.as_ref().map(|u| &u.metadata_profiles) {
                for (key, flag) in [
                    ("title", "title"),
                    ("author", "artist"),
                    ("comment", "comment"),
                ] {
                    if let Some(v) = profiles.get(key).and_then(|b| b.as_str()) {
                        ff_args.push("-metadata".to_string());
                        ff_args.push(format!("{flag}={v}"));
                        has_tag = true;
                    }
                }
                if let Some(v) = profiles.get("video").and_then(|b| b.as_str()) {
                    ff_args.push("-metadata:s:v".to_string());
                    ff_args.push(format!("title={v}"));
                    has_tag = true;
                }
                if let Some(v) = profiles.get("audio").and_then(|b| b.as_str()) {
                    ff_args.push("-metadata:s:a".to_string());
                    ff_args.push(format!("title={v}"));
                    has_tag = true;
                }
                if let Some(v) = profiles.get("subtitle").and_then(|b| b.as_str()) {
                    ff_args.push("-metadata:s:s".to_string());
                    ff_args.push(format!("title={v}"));
                    has_tag = true;
                }
            }
            if has_tag {
                let tagged_path = tmp_dir.join(format!("meta_{target_name}"));
                ff_args.push(tagged_path.to_string_lossy().to_string());
                match ctx.media_runner.run_ffmpeg(&ff_args).await {
                    Ok(()) => {
                        let _ = tokio::fs::remove_file(&final_path).await;
                        final_path = tagged_path;
                    }
                    Err(e) => warn!(error = %e, "FFmpeg metadata tagging failed; uploading original"),
                }
            }
        }

        // 3. Optional IntroSub SRT muxing (/introsub)
        let intro_enabled = user_doc
            .as_ref()
            .and_then(|u| u.metadata_profiles.get("intro_sub"))
            .and_then(|b| b.as_bool())
            .unwrap_or(false);
        let is_video_ext = matches!(ext.as_str(), "mkv" | "mp4" | "mov" | "webm" | "avi" | "m4v");
        if intro_enabled
            && is_video_ext
            && let Some(intro_txt) = user_doc
                .as_ref()
                .and_then(|u| u.metadata_profiles.get("intro_text"))
                .and_then(|b| b.as_str())
                .filter(|s| !s.trim().is_empty())
        {
            let intro_timer = user_doc
                .as_ref()
                .and_then(|u| u.metadata_profiles.get("intro_timer"))
                .and_then(|b| b.as_i64().or_else(|| b.as_i32().map(i64::from)))
                .unwrap_or(5)
                .clamp(1, 60) as u64;
            let intro_pos = user_doc
                .as_ref()
                .and_then(|u| u.metadata_profiles.get("intro_position"))
                .and_then(|b| b.as_str())
                .unwrap_or("intro");
            let video_dur = if intro_pos == "outro" || intro_pos == "both" {
                ctx.media_runner
                    .probe(&final_path)
                    .await
                    .map(|m| m.duration_seconds)
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            let srt_path = tmp_dir.join("intro.srt");
            let srt_body = features::build_intro_srt(intro_txt, intro_timer, intro_pos, video_dur);
            if tokio::fs::write(&srt_path, srt_body).await.is_ok() {
                let intro_out = tmp_dir.join(format!("intro_{target_name}"));
                let mut ff_intro = vec![
                    "-y".to_string(),
                    "-i".to_string(),
                    final_path.to_string_lossy().to_string(),
                    "-i".to_string(),
                    srt_path.to_string_lossy().to_string(),
                    "-map".to_string(),
                    "0".to_string(),
                    "-map".to_string(),
                    "1:0".to_string(),
                    "-c".to_string(),
                    "copy".to_string(),
                ];
                if ext == "mp4" || ext == "mov" {
                    ff_intro.push("-c:s".to_string());
                    ff_intro.push("mov_text".to_string());
                }
                ff_intro.push(intro_out.to_string_lossy().to_string());
                match ctx.media_runner.run_ffmpeg(&ff_intro).await {
                    Ok(()) => {
                        let _ = tokio::fs::remove_file(&final_path).await;
                        final_path = intro_out;
                    }
                    Err(e) => warn!(error = %e, "FFmpeg introsub muxing failed; uploading without intro sub"),
                }
            }
        }

        // 4. Probe media if uploading as video (for duration/width/height attributes & caption)
        let send_as_video = is_video_ext
            && user_doc
                .as_ref()
                .is_some_and(|u| u.media_type.eq_ignore_ascii_case("video"));
        let needs_duration = user_doc
            .as_ref()
            .and_then(|u| u.caption.as_deref())
            .is_some_and(|c| c.contains("{duration}"));
        let manifest = if send_as_video || (is_video_ext && needs_duration) {
            ctx.media_runner.probe(&final_path).await.ok()
        } else {
            None
        };

        let final_size = tokio::fs::metadata(&final_path)
            .await
            .map(|m| m.len())
            .unwrap_or(file_size);

        let uploader_client =
            select_upload_session(final_size, ctx.primary.as_ref(), ctx.companion.as_deref())?;
        let companion_slice;
        let upload_clients: &[Arc<Client>] = if let Some(ref comp) = ctx.companion
            && std::ptr::eq(uploader_client, comp.as_ref())
        {
            companion_slice = [Arc::clone(comp)];
            &companion_slice
        } else {
            &ctx.upload_pool
        };
        ctx.db
            .transition_job(&job_id, crate::db::models::JobStatus::Uploading, None)
            .await;
        *phase_arc.lock().unwrap() = "📤 Uploading";
        *phase_started_arc.lock().unwrap() = Instant::now();
        done_arc.store(0, Ordering::Relaxed);
        total_arc.store(final_size, Ordering::Relaxed);
        let _ = status_msg
            .edit(
                panels::html_message(render_progress_html(
                    "📤 Uploading",
                    &target_name,
                    0,
                    final_size,
                    0.1,
                ))
                .reply_markup(job_buttons(&job_id)),
            )
            .await;

        let uploaded = save_file_parallel_pool(
            upload_clients,
            &final_path,
            &target_name,
            ctx.cfg.upload_workers,
            Some(&ctx.upload_cache),
            Some(&unique_id),
            Some(Arc::clone(&cancel_flag)),
            move |done, total| {
                ul_done.store(done, Ordering::Relaxed);
                ul_total.store(total, Ordering::Relaxed);
            },
        )
        .await?;

        // 4. Custom caption formatting
        let duration_str = manifest
            .as_ref()
            .map(|m| format!("{}s", m.duration_seconds as u64))
            .unwrap_or_else(|| "0s".to_string());
        let caption_html = if let Some(cap) = user_doc.as_ref().and_then(|u| u.caption.as_deref()) {
            cap.replace("{filename}", &panels::html_escape(&target_name))
                .replace("{filesize}", &format_bytes(final_size))
                .replace("{duration}", &duration_str)
        } else {
            panels::html_escape(&target_name)
        };

        let mut out_msg = panels::html_message(caption_html).document(uploaded);
        if send_as_video {
            let m = manifest.unwrap_or_default();
            out_msg = out_msg.attribute(Attribute::Video {
                round_message: false,
                supports_streaming: true,
                duration: Duration::from_secs_f64(m.duration_seconds.max(0.0)),
                w: m.width.unwrap_or(1280) as i32,
                h: m.height.unwrap_or(720) as i32,
            });
        }

        // 5. Attach custom thumbnail (or AniList/TMDB auto-thumb, or auto-extracted video frame)
        if let Some(b64) = user_doc.as_ref().and_then(|u| u.thumb_b64.as_deref())
            && let Ok(Some(thumb)) = features::upload_b64_thumbnail(&ctx, b64).await
        {
            out_msg = out_msg.thumbnail(thumb);
        } else if let Some(eng) = user_doc
            .as_ref()
            .map(|u| u.thumb_engine.as_str())
            .filter(|e| !e.eq_ignore_ascii_case("off"))
            && let Some(thumb) =
                features::fetch_auto_thumbnail(&ctx, eng, &parse_filename(&orig_name).title).await
        {
            out_msg = out_msg.thumbnail(thumb);
        } else if send_as_video {
            let auto_thumb = tmp_dir.join("auto_thumb.jpg");
            let ff_thumb = vec![
                "-y".to_string(),
                "-ss".to_string(),
                "00:00:02".to_string(),
                "-i".to_string(),
                final_path.to_string_lossy().to_string(),
                "-vframes".to_string(),
                "1".to_string(),
                "-vf".to_string(),
                "scale=320:-1".to_string(),
                auto_thumb.to_string_lossy().to_string(),
            ];
            if ctx.media_runner.run_ffmpeg(&ff_thumb).await.is_ok()
                && let Ok(thumb) = ctx.primary.upload_file(&auto_thumb).await
            {
                out_msg = out_msg.thumbnail(thumb);
            }
        }

        let sent_msg = msg.respond(out_msg).await?;
        if ctx.cfg.dump_channel != 0
            && let Some(sent_media) = sent_msg.media()
            && let Some(dump_ref) = resolve_dump_peer(&ctx).await
        {
            let uname_disp = if !sender_username.is_empty() {
                format!("@{sender_username}")
            } else {
                "None".to_string()
            };
            let name_disp = if !sender_name.is_empty() {
                panels::html_escape(&sender_name)
            } else {
                format!("User {user_id}")
            };
            let dump_caption = format!(
                "<blockquote><b>≡ 𝗨𝗦𝗘𝗥 𝗗𝗘𝗧𝗔𝗜𝗟𝗦</b>\n\
                 ◍ <b>ID :</b> <code>{user_id}</code> | <b>Nᴀᴍᴇ :</b> {name_disp} | <b>Usᴇʀɴᴀᴍᴇ :</b> {}\n\n\
                 ❐ <b>Oʀɪɢɪɴᴀʟ :</b> <code>{}</code>\n\n\
                 ❐ <b>Rᴇɴᴀᴍᴇᴅ :</b> <code>{}</code></blockquote>",
                panels::html_escape(&uname_disp),
                panels::html_escape(&doc_name),
                panels::html_escape(&target_name),
            );
            let dump_msg = panels::html_message(dump_caption).copy_media(&sent_media);
            if let Err(e) = ctx.primary.send_message(dump_ref, dump_msg).await {
                warn!(error = %e, dump_channel = ctx.cfg.dump_channel, "Failed to send renamed file to DUMP_CHANNEL");
            }
        }
        let rlogs = ctx.db.collection::<bson::Document>(crate::db::COL_RENAME_LOGS);
        let _ = rlogs
            .update_one(
                doc! { "user_id": user_id },
                doc! {
                    "$inc": { "rename_count": 1_i64 },
                    "$set": { "last_rename": bson::DateTime::now() }
                },
            )
            .upsert(true)
            .await;
        let col = ctx.db.collection::<bson::Document>(crate::db::COL_USERS);
        let _ = col
            .update_one(
                doc! { "_id": user_id },
                doc! { "$inc": { "rename_count": 1_i64 } },
            )
            .await;
        Ok::<(), anyhow::Error>(())
    }
    .await;

    ctx.active_jobs.remove(&job_id);
    let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
    match result {
        Ok(()) => {
            ctx.db
                .transition_job(&job_id, crate::db::models::JobStatus::Done, None)
                .await;
            let _ = status_msg.delete().await;
        }
        Err(err) => {
            let err_s = err.to_string();
            let final_st = if err_s.contains("cancelled") || cancel_flag.load(Ordering::Relaxed) {
                crate::db::models::JobStatus::Cancelled
            } else {
                crate::db::models::JobStatus::Failed
            };
            ctx.db
                .transition_job(&job_id, final_st, Some(&err_s))
                .await;
            let _ = status_msg
                .edit(panels::html_message(format!(
                    "<blockquote>✗ <b>Failed:</b> <code>{}</code></blockquote>",
                    panels::html_escape(&err_s)
                )))
                .await;
        }
    }
    });
    Ok(())
}

async fn resolve_dump_peer(ctx: &BotContext) -> Option<PeerRef> {
    if let Some(cached) = *ctx.dump_peer.read().await {
        return Some(cached);
    }
    let chat_id = ctx.cfg.dump_channel;
    if chat_id == 0 {
        return None;
    }
    if let Some(bare) = (-chat_id).checked_sub(1_000_000_000_000)
        && chat_id < -1_000_000_000_000
    {
        if let Ok(tl::enums::messages::Chats::Chats(chats)) = ctx
            .primary
            .invoke(&tl::functions::channels::GetChannels {
                id: vec![tl::enums::InputChannel::Channel(tl::types::InputChannel {
                    channel_id: bare,
                    access_hash: 0,
                })],
            })
            .await
        {
            for chat in chats.chats {
                if let tl::enums::Chat::Channel(ch) = chat
                    && let Some(hash) = ch.access_hash
                {
                    let input_peer = tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                        channel_id: ch.id,
                        access_hash: hash,
                    });
                    let pref = PeerRef::from(&input_peer);
                    *ctx.dump_peer.write().await = Some(pref);
                    return Some(pref);
                }
            }
        }
    }
    peer_ref_from_chat_id(chat_id)
}

fn peer_ref_from_chat_id(chat_id: i64) -> Option<PeerRef> {
    if chat_id == 0 {
        return None;
    }
    let id = if let Some(bare) = (-chat_id).checked_sub(1_000_000_000_000)
        && chat_id < -1_000_000_000_000
    {
        PeerId::channel(bare)
    } else if chat_id < 0 {
        PeerId::chat(-chat_id)
    } else {
        PeerId::user(chat_id)
    };
    Some(PeerRef {
        id: id?,
        auth: PeerAuth::default(),
    })
}

fn job_buttons(job_id: &str) -> ReplyMarkup {
    ReplyMarkup::from_buttons(&[vec![
        Button::data("🔄 Refresh", format!("refresh_{job_id}").into_bytes()),
        Button::data("✘ Cancel", format!("cancel_{job_id}").into_bytes()),
    ]])
}

fn render_progress_html(
    phase: &str,
    file_name: &str,
    done: u64,
    total: u64,
    elapsed_secs: f64,
) -> String {
    let pct = if total > 0 {
        ((done as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let filled = ((pct / 10.0).round() as usize).min(10);
    let bar = format!("{}{}", "█".repeat(filled), "░".repeat(10 - filled));
    let speed = done as f64 / elapsed_secs.max(0.1);
    let eta_secs = if speed > 1.0 && total > done {
        ((total - done) as f64 / speed) as u64
    } else {
        0
    };
    format!(
        "<blockquote><b>{phase}:</b> <code>{}</code></blockquote>\n\
         <blockquote><code>[{bar}] {pct:.1}%</code>\n\
         ›› <b>Progress:</b> <code>{} / {}</code>\n\
         ›› <b>Speed:</b> <code>{}/s</code>  •  <b>ETA:</b> <code>{}s</code>\n\
         <i>Tap 🔄 Refresh to update progress</i></blockquote>",
        panels::html_escape(file_name),
        format_bytes(done),
        format_bytes(total),
        format_bytes(speed as u64),
        eta_secs
    )
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
