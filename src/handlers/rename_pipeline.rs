use anyhow::Result;
use bson::doc;
use grammers_client::Client;
use grammers_client::media::{Attribute, Downloadable, Media};
use grammers_client::message::{Button, ReplyMarkup};
use grammers_client::update::Message;
use grammers_session::types::{PeerAuth, PeerId, PeerRef};
use grammers_tl_types as tl;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tracing::warn;
use uuid::Uuid;

use crate::handlers::{ActiveJob, BotContext, features, panels};
use crate::media::antinsfw::contains_nsfw;
use crate::media::rename_engine::{apply_template, parse_filename, sanitize_filename};
use crate::telegram::access::AccessDecision;
use crate::telegram::downloader::download_mtproto_parallel;
use crate::telegram::uploader::{save_file_parallel_pool, select_upload_session};
pub async fn handle_media_intake(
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

        // 2b. Optional FFmpeg audio conversion (`audio_conv_enabled`)
        if user_doc.as_ref().is_some_and(|u| u.audio_conv_enabled) && is_av {
            let fmt = user_doc
                .as_ref()
                .map(|u| u.audio_format.as_str())
                .unwrap_or("aac");
            let bitrate = user_doc
                .as_ref()
                .map(|u| u.audio_bitrate.as_str())
                .unwrap_or("128k");
            let acodec = match fmt.to_ascii_lowercase().as_str() {
                "opus" => "libopus",
                "mp3" => "libmp3lame",
                "flac" => "flac",
                _ => "aac",
            };
            let conv_out = tmp_dir.join(format!("aud_{target_name}"));
            let ff_aud = vec![
                "-y".to_string(),
                "-i".to_string(),
                final_path.to_string_lossy().to_string(),
                "-map".to_string(),
                "0".to_string(),
                "-c:v".to_string(),
                "copy".to_string(),
                "-c:s".to_string(),
                "copy".to_string(),
                "-c:a".to_string(),
                acodec.to_string(),
                "-b:a".to_string(),
                bitrate.to_string(),
                conv_out.to_string_lossy().to_string(),
            ];
            match ctx.media_runner.run_ffmpeg(&ff_aud).await {
                Ok(()) => {
                    let _ = tokio::fs::remove_file(&final_path).await;
                    final_path = conv_out;
                }
                Err(e) => warn!(error = %e, "FFmpeg audio conversion failed; keeping original audio"),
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

pub fn job_buttons(job_id: &str) -> ReplyMarkup {
    ReplyMarkup::from_buttons(&[vec![
        Button::data("🔄 Refresh", format!("refresh_{job_id}").into_bytes()),
        Button::data("✘ Cancel", format!("cancel_{job_id}").into_bytes()),
    ]])
}

pub fn render_progress_html(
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
