use anyhow::Result;
use base64::Engine;
use grammers_client::media::{Media, Uploaded};
use grammers_client::message::{Button, ReplyMarkup};
use grammers_client::update::{CallbackQuery, Message};
use std::path::PathBuf;
use std::time::Duration;
use uuid::Uuid;

use crate::db::models::UserDoc;
use crate::handlers::{BotContext, panels};
use crate::media::pdf_cbz::normalize_thumbnail_jpeg;
use crate::telegram::router::CommandRoute;

pub async fn dispatch_feature_command(
    ctx: &BotContext,
    msg: &Message,
    user_id: i64,
    user_doc: Option<&UserDoc>,
    route: CommandRoute,
    args: &str,
) -> Result<bool> {
    match route {
        CommandRoute::Leaderboard => {
            let top = ctx.db.top_renamers(10).await.unwrap_or_default();
            let body = if top.is_empty() {
                "<blockquote><i>No rename activity recorded yet.</i></blockquote>".to_string()
            } else {
                let users_col = ctx.db.collection::<bson::Document>(crate::db::COL_USERS);
                let mut lines = Vec::with_capacity(top.len());
                for (i, (uid, cnt)) in top.iter().enumerate() {
                    let medal = match i {
                        0 => "🥇",
                        1 => "🥈",
                        2 => "🥉",
                        _ => "🏅",
                    };
                    let mut display_name = format!("User {uid}");
                    if let Ok(Some(udoc)) = users_col.find_one(bson::doc! { "_id": *uid }).await {
                        if let Ok(fname) = udoc.get_str("first_name")
                            && !fname.trim().is_empty()
                        {
                            display_name = panels::html_escape(fname.trim());
                        } else if let Ok(uname) = udoc.get_str("username")
                            && !uname.trim().is_empty()
                        {
                            display_name = format!("@{}", panels::html_escape(uname.trim()));
                        }
                    }
                    lines.push(format!(
                        "{medal} <a href=\"tg://user?id={uid}\">{display_name}</a> — <b>{cnt}</b> files"
                    ));
                }
                format!(
                    "<blockquote><b>🏆 ᴛᴏᴘ ʀᴇɴᴀᴍᴇʀs ʟᴇᴀᴅᴇʀʙᴏᴀʀᴅ</b></blockquote>\n<blockquote>{}</blockquote>",
                    lines.join("\n")
                )
            };
            panels::respond_with_optional_photo(
                msg,
                body,
                &ctx.cfg.leaderboard_pic,
                Some(panels::close_msg_buttons()),
            )
            .await;
        }
        CommandRoute::GetThumb => {
            let Ok(Some(replied)) = msg.get_reply().await else {
                let _ = msg
                    .respond(panels::html_message(
                        "<blockquote><b>Usage:</b> Reply to a video or document with <code>/gthumb</code> to extract its embedded thumbnail.</blockquote>".to_string(),
                    ))
                    .await;
                return Ok(true);
            };
            let Some(Media::Document(doc)) = replied.media() else {
                let _ = msg
                    .respond(panels::html_message(
                        "<blockquote>⚠️ Reply to a document or video file to extract its thumbnail.</blockquote>".to_string(),
                    ))
                    .await;
                return Ok(true);
            };
            let thumbs = doc.thumbs();
            let Some(best_thumb) = thumbs.last() else {
                let _ = msg
                    .respond(panels::html_message(
                        "<blockquote>⚠️ No embedded thumbnail found in this file.</blockquote>".to_string(),
                    ))
                    .await;
                return Ok(true);
            };
            let tmp_path =
                std::env::temp_dir().join(format!("gthumb_{}.jpg", Uuid::new_v4().simple()));
            let res = async {
                ctx.primary.download_media(best_thumb, &tmp_path).await?;
                let uploaded = ctx.primary.upload_file(&tmp_path).await?;
                msg.respond(
                    panels::html_message(
                        "<blockquote><b>🖼 Extracted Thumbnail</b></blockquote>".to_string(),
                    )
                    .photo(uploaded),
                )
                .await?;
                Ok::<(), anyhow::Error>(())
            }
            .await;
            let _ = tokio::fs::remove_file(&tmp_path).await;
            if let Err(err) = res {
                let _ = msg
                    .respond(panels::html_message(format!(
                        "<blockquote>✗ Failed to extract thumbnail: <code>{}</code></blockquote>",
                        panels::html_escape(&err.to_string())
                    )))
                    .await;
            }
        }
        CommandRoute::Thumb => {
            let cmd_text = msg.text().to_ascii_lowercase();
            let wants_view = cmd_text.starts_with("/vthumb")
                || cmd_text.starts_with("/viewthumb")
                || cmd_text.starts_with("/view_thumb")
                || cmd_text.starts_with("/showthumb")
                || cmd_text.starts_with("/mythumb");

            if !wants_view {
                if let Ok(Some(replied)) = msg.get_reply().await
                    && let Some(Media::Photo(_)) = replied.media()
                    && let Some(media) = replied.media()
                {
                    save_user_thumbnail(ctx, user_id, &media).await?;
                    let _ = msg
                        .respond(panels::html_message(
                            "<blockquote>✓ <b>Custom thumbnail saved!</b></blockquote>".to_string(),
                        ))
                        .await;
                    return Ok(true);
                }
            }

            if let Some(b64) = user_doc.and_then(|u| u.thumb_b64.as_deref()) {
                if let Ok(Some(uploaded)) = upload_b64_thumbnail(ctx, b64).await {
                    let _ = msg
                        .respond(
                            panels::html_message(
                                "<blockquote><b>🖼 Your custom thumbnail</b></blockquote>\n\
                                 <blockquote><i>Send any photo anytime to replace it, or /delthumb to remove.</i></blockquote>"
                                    .to_string(),
                            )
                            .photo(uploaded),
                        )
                        .await;
                    return Ok(true);
                }
            }

            let has_legacy = user_doc.and_then(|u| u.file_id.as_deref()).is_some();
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>🖼 ᴄᴜsᴛᴏᴍ ᴛʜᴜᴍʙɴᴀɪʟ:</b> <code>{}</code></blockquote>\n\
                         <blockquote><i>Send a photo directly (or reply to a photo with /sthumb) to set your thumbnail.</i></blockquote>",
                        if has_legacy { "Legacy ID stored (send a new photo to refresh)" } else { "Not set" }
                    ))
                    .reply_markup(panels::close_msg_buttons()),
                )
                .await;
        }
        CommandRoute::DelThumb => {
            ctx.db
                .set_user_field(user_id, "file_id", bson::Bson::Null)
                .await?;
            ctx.db
                .set_user_field(user_id, "thumb_b64", bson::Bson::Null)
                .await?;
            let _ = msg
                .respond(panels::html_message(
                    "<blockquote>✓ Thumbnail cleared.</blockquote>".to_string(),
                ))
                .await;
        }
        CommandRoute::Caption => {
            if args.is_empty() {
                let cur = user_doc
                    .and_then(|u| u.caption.as_deref())
                    .unwrap_or("Not set");
                let _ = msg
                    .respond(
                        panels::html_message(format!(
                            "<blockquote><b>📝 ᴄᴀᴘᴛɪᴏɴ:</b> <code>{}</code></blockquote>",
                            panels::html_escape(cur)
                        ))
                        .reply_markup(panels::close_msg_buttons()),
                    )
                    .await;
            } else {
                ctx.db
                    .set_user_field(user_id, "caption", bson::Bson::String(args.to_string()))
                    .await?;
                let _ = msg
                    .respond(panels::html_message(
                        "<blockquote>✓ Custom caption saved.</blockquote>".to_string(),
                    ))
                    .await;
            }
        }
        CommandRoute::DelCaption => {
            ctx.db
                .set_user_field(user_id, "caption", bson::Bson::Null)
                .await?;
            let _ = msg
                .respond(panels::html_message(
                    "<blockquote>✓ Custom caption cleared.</blockquote>".to_string(),
                ))
                .await;
        }
        CommandRoute::SetSource => {
            let kb = ReplyMarkup::from_buttons(&[
                vec![
                    Button::data("File Name", b"setsource_filename".to_vec()),
                    Button::data("Caption", b"setsource_caption".to_vec()),
                ],
                vec![Button::data("✘ Close", b"close_msg".to_vec())],
            ]);
            let _ = msg
                .respond(
                    panels::html_message(
                        "<blockquote><b>Select rename source:</b></blockquote>".to_string(),
                    )
                    .reply_markup(kb),
                )
                .await;
        }
        CommandRoute::AutoThumb => {
            let cur = user_doc.map(|u| u.thumb_engine.as_str()).unwrap_or("off");
            let kb = ReplyMarkup::from_buttons(&[
                vec![
                    Button::data("AniList", b"thumb_engine_anilist".to_vec()),
                    Button::data("TMDB", b"thumb_engine_tmdb".to_vec()),
                    Button::data("Off", b"thumb_engine_off".to_vec()),
                ],
                vec![Button::data("✘ Close", b"close_msg".to_vec())],
            ]);
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>🎨 ᴀᴜᴛᴏ-ᴛʜᴜᴍʙ ᴇɴɢɪɴᴇ:</b> <code>{}</code></blockquote>",
                        panels::html_escape(cur)
                    ))
                    .reply_markup(kb),
                )
                .await;
        }
        CommandRoute::Metadata => {
            let (text, kb) = metadata_panel(user_doc);
            let _ = msg
                .respond(panels::html_message(text).reply_markup(kb))
                .await;
        }
        CommandRoute::MediaInfo => {
            let Ok(Some(replied)) = msg.get_reply().await else {
                let _ = msg
                    .respond(panels::html_message(
                        "<blockquote><b>Usage:</b> Reply to a video, audio, or document with <code>/mediainfo</code>.</blockquote>".to_string(),
                    ))
                    .await;
                return Ok(true);
            };
            let Some(Media::Document(doc)) = replied.media() else {
                let _ = msg
                    .respond(panels::html_message(
                        "<blockquote>⚠️ Reply to a document, video, or audio file.</blockquote>".to_string(),
                    ))
                    .await;
                return Ok(true);
            };
            let name = doc.name().unwrap_or("unknown");
            let size = doc.size().unwrap_or(0) as u64;
            let mime = doc.mime_type().unwrap_or("application/octet-stream");
            let tg_dur = doc.duration().map(|d| format!("{:.1}s", d)).unwrap_or_else(|| "N/A".to_string());

            let mut probe_details = String::new();
            if size > 0 && size <= 25 * 1024 * 1024 {
                let tmp_path = std::env::temp_dir().join(format!("mi_{}_{}", Uuid::new_v4().simple(), name));
                if ctx.primary.download_media(&Media::Document(doc.clone()), &tmp_path).await.is_ok() {
                    if let Ok(m) = ctx.media_runner.probe(&tmp_path).await {
                        let res = match (m.width, m.height) {
                            (Some(w), Some(h)) => format!("{w}x{h}"),
                            _ => "N/A".to_string(),
                        };
                        let audio_langs = if m.audio_languages.is_empty() {
                            "N/A".to_string()
                        } else {
                            m.audio_languages.join(", ")
                        };
                        let sub_langs = if m.subtitle_languages.is_empty() {
                            "N/A".to_string()
                        } else {
                            m.subtitle_languages.join(", ")
                        };
                        probe_details = format!(
                            "\n• <b>Format:</b> <code>{}</code>\n\
                             • <b>Video Codec:</b> <code>{}</code> (<code>{res}</code>)\n\
                             • <b>Duration:</b> <code>{:.1}s</code>\n\
                             • <b>Audio Tracks:</b> <code>{}</code>\n\
                             • <b>Subtitles:</b> <code>{}</code>",
                            panels::html_escape(m.format_name.as_deref().unwrap_or("N/A")),
                            panels::html_escape(m.video_codec.as_deref().unwrap_or("N/A")),
                            m.duration_seconds,
                            panels::html_escape(&audio_langs),
                            panels::html_escape(&sub_langs),
                        );
                    }
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                }
            }

            let size_mb = size as f64 / (1024.0 * 1024.0);
            let body = format!(
                "<blockquote><b>📊 ᴍᴇᴅɪᴀ ɪɴꜰᴏ</b></blockquote>\n\
                 <blockquote>\
                 • <b>File:</b> <code>{}</code>\n\
                 • <b>Size:</b> <code>{size_mb:.2} MB</code> (<code>{size} B</code>)\n\
                 • <b>MIME:</b> <code>{}</code>\n\
                 • <b>TG Duration:</b> <code>{tg_dur}</code>{probe_details}\
                 </blockquote>",
                panels::html_escape(name),
                panels::html_escape(mime),
            );
            let _ = msg
                .respond(panels::html_message(body).reply_markup(panels::close_msg_buttons()))
                .await;
        }
        CommandRoute::PdfPanel => {
            let (text, kb) = pdf_panel(user_doc);
            panels::respond_with_optional_photo(msg, text, &ctx.cfg.pdf_pic, Some(kb)).await;
        }
        CommandRoute::SetPdfRemove => {
            if args.is_empty() {
                let cur = profile_str(user_doc, "pdf_remove", "None");
                let _ = msg
                    .respond(panels::html_message(format!(
                        "<blockquote><b>🗑 PDF/CBZ Remove Pages:</b> <code>{}</code></blockquote>\n\
                         <blockquote>Usage: <code>/set_pdf_remove 1,2,-1</code> or <code>/set_pdf_remove off</code></blockquote>",
                        panels::html_escape(cur)
                    )))
                    .await;
            } else {
                let val = if args.eq_ignore_ascii_case("off") || args.eq_ignore_ascii_case("none") {
                    bson::Bson::Null
                } else {
                    bson::Bson::String(args.to_string())
                };
                ctx.db
                    .set_user_field(user_id, "metadata_profiles.pdf_remove", val)
                    .await?;
                let _ = msg
                    .respond(panels::html_message(format!(
                        "<blockquote>✓ <b>PDF/CBZ page removal updated:</b> <code>{}</code></blockquote>",
                        panels::html_escape(args)
                    )))
                    .await;
            }
        }
        CommandRoute::BannerPlace => {
            let cur = profile_str(user_doc, "banner_place", "off");
            let next = if cur == "start" {
                "end"
            } else if cur == "end" {
                "off"
            } else {
                "start"
            };
            ctx.db
                .set_user_field(
                    user_id,
                    "metadata_profiles.banner_place",
                    bson::Bson::String(next.to_string()),
                )
                .await?;
            let _ = msg
                .respond(panels::html_message(format!(
                    "<blockquote>✓ <b>Banner placement set to:</b> <code>{next}</code></blockquote>"
                )))
                .await;
        }
        CommandRoute::AddPdf | CommandRoute::PdfExtract => {
            let cur = profile_bool(user_doc, "pdf_cbz_convert", false);
            let next = !cur;
            ctx.db
                .set_user_field(
                    user_id,
                    "metadata_profiles.pdf_cbz_convert",
                    bson::Bson::Boolean(next),
                )
                .await?;
            let _ = msg
                .respond(panels::html_message(format!(
                    "<blockquote>✓ <b>Archive → CBZ repackaging:</b> <code>{}</code></blockquote>",
                    if next { "Enabled" } else { "Disabled" }
                )))
                .await;
        }
        CommandRoute::IntroSub => {
            let (text, kb) = introsub_panel(user_doc);
            let _ = msg
                .respond(panels::html_message(text).reply_markup(kb))
                .await;
        }
        _ => return Ok(false),
    }

    Ok(true)
}

pub async fn handle_feature_callback(
    ctx: &BotContext,
    query: &CallbackQuery,
    user_id: i64,
    data: &str,
) -> Result<bool> {
    if let Some(src) = data.strip_prefix("setsource_") {
        ctx.db
            .set_user_field(
                user_id,
                "rename_source",
                bson::Bson::String(src.to_string()),
            )
            .await?;
        let _ = query
            .answer()
            .edit(panels::html_message(format!(
                "<blockquote>✓ Rename source set to <code>{}</code></blockquote>",
                panels::html_escape(src)
            )))
            .await;
        return Ok(true);
    }
    if let Some(eng) = data.strip_prefix("thumb_engine_") {
        ctx.db
            .set_user_field(user_id, "thumb_engine", bson::Bson::String(eng.to_string()))
            .await?;
        ctx.db
            .set_user_field(user_id, "anilist_thumb", bson::Bson::Boolean(eng != "off"))
            .await?;
        let _ = query
            .answer()
            .edit(panels::html_message(format!(
                "<blockquote>✓ Auto-thumb engine set to <code>{}</code></blockquote>",
                panels::html_escape(eng)
            )))
            .await;
        return Ok(true);
    }
    if data == "meta_toggle" {
        let user_doc = ctx.db.ensure_user(user_id, "", "").await.ok();
        let next = !profile_bool(user_doc.as_ref(), "metadata_enabled", false);
        ctx.db
            .set_user_field(
                user_id,
                "metadata_profiles.metadata_enabled",
                bson::Bson::Boolean(next),
            )
            .await?;
        let updated = ctx.db.ensure_user(user_id, "", "").await.ok();
        let (text, kb) = metadata_panel(updated.as_ref());
        let _ = query
            .answer()
            .edit(panels::html_message(text).reply_markup(kb))
            .await;
        return Ok(true);
    }
    if data == "meta_reset" {
        for key in ["title", "author", "audio", "subtitle", "comment"] {
            let _ = ctx
                .db
                .set_user_field(user_id, &format!("metadata_profiles.{key}"), bson::Bson::Null)
                .await;
        }
        let _ = ctx
            .db
            .set_user_field(
                user_id,
                "metadata_profiles.metadata_enabled",
                bson::Bson::Boolean(false),
            )
            .await;
        let updated = ctx.db.ensure_user(user_id, "", "").await.ok();
        let (text, kb) = metadata_panel(updated.as_ref());
        let _ = query
            .answer()
            .edit(panels::html_message(text).reply_markup(kb))
            .await;
        return Ok(true);
    }
    if let Some(field) = data.strip_prefix("meta_set:") {
        let allowed = ["title", "author", "video", "audio", "subtitle", "comment"];
        if allowed.contains(&field) {
            let _ = query.answer().text("Send the value in chat (60s)").send().await;
            let Some(chat_peer) = query.peer_ref().await.ok().flatten() else {
                return Ok(true);
            };
            let ctx_c = ctx.clone();
            let field_owned = field.to_string();
            tokio::spawn(async move {
                let _ = ctx_c
                    .primary
                    .send_message(
                        chat_peer,
                        panels::html_message(format!(
                            "<blockquote>✏️ Send the new <b>{}</b> value within 60s (or send <code>clear</code> to remove):</blockquote>",
                            panels::html_escape(&field_owned)
                        )),
                    )
                    .await;
                if let Some(input) = ctx_c
                    .listener
                    .wait_for_text(user_id, Duration::from_secs(60))
                    .await
                {
                    let val = input.text.trim();
                    let bson_val = if val.eq_ignore_ascii_case("clear") {
                        bson::Bson::Null
                    } else {
                        bson::Bson::String(val.to_string())
                    };
                    let _ = ctx_c
                        .db
                        .set_user_field(
                            user_id,
                            &format!("metadata_profiles.{field_owned}"),
                            bson_val,
                        )
                        .await;
                    let _ = ctx_c
                        .db
                        .set_user_field(
                            user_id,
                            "metadata_profiles.metadata_enabled",
                            bson::Bson::Boolean(true),
                        )
                        .await;
                    let _ = ctx_c
                        .primary
                        .send_message(
                            chat_peer,
                            panels::html_message(format!(
                                "<blockquote>✓ Metadata <b>{}</b> updated! Use /metadata to view.</blockquote>",
                                panels::html_escape(&field_owned)
                            )),
                        )
                        .await;
                }
            });
            return Ok(true);
        }
    }
    if data == "pdf_toggle_cbz" {
        let user_doc = ctx.db.ensure_user(user_id, "", "").await.ok();
        let next = !profile_bool(user_doc.as_ref(), "pdf_cbz_convert", false);
        ctx.db
            .set_user_field(
                user_id,
                "metadata_profiles.pdf_cbz_convert",
                bson::Bson::Boolean(next),
            )
            .await?;
        let updated = ctx.db.ensure_user(user_id, "", "").await.ok();
        let (text, kb) = pdf_panel(updated.as_ref());
        let _ = query
            .answer()
            .edit(panels::html_message(text).reply_markup(kb))
            .await;
        return Ok(true);
    }
    if data == "pdf_banner_cycle" {
        let user_doc = ctx.db.ensure_user(user_id, "", "").await.ok();
        let cur = profile_str(user_doc.as_ref(), "banner_place", "off");
        let next = match cur {
            "start" => "end",
            "end" => "off",
            _ => "start",
        };
        ctx.db
            .set_user_field(
                user_id,
                "metadata_profiles.banner_place",
                bson::Bson::String(next.to_string()),
            )
            .await?;
        let updated = ctx.db.ensure_user(user_id, "", "").await.ok();
        let (text, kb) = pdf_panel(updated.as_ref());
        let _ = query
            .answer()
            .edit(panels::html_message(text).reply_markup(kb))
            .await;
        return Ok(true);
    }
    if data == "introsub_toggle" {
        let user_doc = ctx.db.ensure_user(user_id, "", "").await.ok();
        let next = !profile_bool(user_doc.as_ref(), "intro_sub", false);
        ctx.db
            .set_user_field(
                user_id,
                "metadata_profiles.intro_sub",
                bson::Bson::Boolean(next),
            )
            .await?;
        let updated = ctx.db.ensure_user(user_id, "", "").await.ok();
        let (text, kb) = introsub_panel(updated.as_ref());
        let _ = query
            .answer()
            .edit(panels::html_message(text).reply_markup(kb))
            .await;
        return Ok(true);
    }
    if data == "introsub_set_text" {
        let _ = query.answer().text("Send intro text in chat (60s)").send().await;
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
                        "<blockquote>✏️ Send the <b>Intro/Outro Subtitle Text</b> within 60s (or <code>clear</code>):</blockquote>"
                            .to_string(),
                    ),
                )
                .await;
            if let Some(input) = ctx_c
                .listener
                .wait_for_text(user_id, Duration::from_secs(60))
                .await
            {
                let val = input.text.trim();
                let bson_val = if val.eq_ignore_ascii_case("clear") {
                    bson::Bson::Null
                } else {
                    bson::Bson::String(val.to_string())
                };
                let _ = ctx_c
                    .db
                    .set_user_field(user_id, "metadata_profiles.intro_text", bson_val)
                    .await;
                let _ = ctx_c
                    .primary
                    .send_message(
                        chat_peer,
                        panels::html_message(
                            "<blockquote>✓ Intro subtitle text updated! Use /introsub to view.</blockquote>"
                                .to_string(),
                        ),
                    )
                    .await;
            }
        });
        return Ok(true);
    }
    Ok(false)
}

fn profile_bool(user_doc: Option<&UserDoc>, key: &str, default: bool) -> bool {
    user_doc
        .and_then(|u| u.metadata_profiles.get(key))
        .and_then(|b| b.as_bool())
        .unwrap_or(default)
}

fn profile_str<'a>(user_doc: Option<&'a UserDoc>, key: &str, default: &'a str) -> &'a str {
    user_doc
        .and_then(|u| u.metadata_profiles.get(key))
        .and_then(|b| b.as_str())
        .unwrap_or(default)
}

fn metadata_panel(user_doc: Option<&UserDoc>) -> (String, ReplyMarkup) {
    let enabled = profile_bool(user_doc, "metadata_enabled", false);
    let title = profile_str(user_doc, "title", "Not set");
    let author = profile_str(user_doc, "author", "Not set");
    let video = profile_str(user_doc, "video", "Not set");
    let audio = profile_str(user_doc, "audio", "Not set");
    let subtitle = profile_str(user_doc, "subtitle", "Not set");
    let comment = profile_str(user_doc, "comment", "Not set");

    let text = format!(
        "<blockquote><b>🏷 ᴍᴇᴛᴀᴅᴀᴛᴀ ᴇᴅɪᴛᴏʀ</b></blockquote>\n\
         <blockquote>\
         • <b>Status:</b> <code>{}</code>\n\
         • <b>Title:</b> <code>{}</code>\n\
         • <b>Author:</b> <code>{}</code>\n\
         • <b>Video Tag:</b> <code>{}</code>\n\
         • <b>Audio Tag:</b> <code>{}</code>\n\
         • <b>Subtitle Tag:</b> <code>{}</code>\n\
         • <b>Comment:</b> <code>{}</code>\
         </blockquote>",
        if enabled { "🟢 Enabled" } else { "🔴 Disabled" },
        panels::html_escape(title),
        panels::html_escape(author),
        panels::html_escape(video),
        panels::html_escape(audio),
        panels::html_escape(subtitle),
        panels::html_escape(comment),
    );
    let kb = ReplyMarkup::from_buttons(&[
        vec![Button::data(
            if enabled {
                "🔴 Disable Metadata"
            } else {
                "🟢 Enable Metadata"
            },
            b"meta_toggle".to_vec(),
        )],
        vec![
            Button::data("✏️ Title", b"meta_set:title".to_vec()),
            Button::data("✏️ Author", b"meta_set:author".to_vec()),
        ],
        vec![
            Button::data("🎬 Video", b"meta_set:video".to_vec()),
            Button::data("🔊 Audio", b"meta_set:audio".to_vec()),
        ],
        vec![
            Button::data("💬 Subtitle", b"meta_set:subtitle".to_vec()),
            Button::data("📝 Comment", b"meta_set:comment".to_vec()),
        ],
        vec![
            Button::data("🗑 Reset", b"meta_reset".to_vec()),
            Button::data("✘ Close", b"close_msg".to_vec()),
        ],
    ]);
    (text, kb)
}

fn pdf_panel(user_doc: Option<&UserDoc>) -> (String, ReplyMarkup) {
    let cbz = profile_bool(user_doc, "pdf_cbz_convert", false);
    let remove_pages = profile_str(user_doc, "pdf_remove", "None");
    let banner = profile_str(user_doc, "banner_place", "off");
    let text = format!(
        "<blockquote><b>📚 ᴘᴅꜰ &amp; ᴄʙᴢ ᴛᴏᴏʟs</b></blockquote>\n\
         <blockquote>\
         • <b>Archive → CBZ Repack:</b> <code>{}</code>\n\
         • <b>Remove Pages:</b> <code>{}</code> <i>(/set_pdf_remove)</i>\n\
         • <b>Banner Place:</b> <code>{}</code> <i>(/banner_place)</i>\
         </blockquote>",
        if cbz { "🟢 Enabled" } else { "🔴 Disabled" },
        panels::html_escape(remove_pages),
        panels::html_escape(banner),
    );
    let kb = ReplyMarkup::from_buttons(&[
        vec![Button::data(
            if cbz {
                "🔴 Disable CBZ Repack"
            } else {
                "🟢 Enable CBZ Repack"
            },
            b"pdf_toggle_cbz".to_vec(),
        )],
        vec![Button::data(
            format!("🖼 Banner: {banner}"),
            b"pdf_banner_cycle".to_vec(),
        )],
        vec![Button::data("✘ Close", b"close_msg".to_vec())],
    ]);
    (text, kb)
}

fn introsub_panel(user_doc: Option<&UserDoc>) -> (String, ReplyMarkup) {
    let enabled = profile_bool(user_doc, "intro_sub", false);
    let text_val = profile_str(user_doc, "intro_text", "Not set");
    let text = format!(
        "<blockquote><b>🎬 ɪɴᴛʀᴏ / ᴏᴜᴛʀᴏ sᴜʙᴛɪᴛʟᴇ</b></blockquote>\n\
         <blockquote>\
         • <b>Status:</b> <code>{}</code>\n\
         • <b>Intro Text:</b> <code>{}</code>\n\
         </blockquote>",
        if enabled { "🟢 Enabled" } else { "🔴 Disabled" },
        panels::html_escape(text_val),
    );
    let kb = ReplyMarkup::from_buttons(&[
        vec![Button::data(
            if enabled {
                "🔴 Disable IntroSub"
            } else {
                "🟢 Enable IntroSub"
            },
            b"introsub_toggle".to_vec(),
        )],
        vec![Button::data("✏️ Set Intro Text", b"introsub_set_text".to_vec())],
        vec![Button::data("✘ Close", b"close_msg".to_vec())],
    ]);
    (text, kb)
}

/// Downloads a Telegram `Media::Photo`, normalizes to 320px JPEG, and stores `thumb_b64` in MongoDB.
pub async fn save_user_thumbnail(ctx: &BotContext, user_id: i64, media: &Media) -> Result<()> {
    let tmp_dir = PathBuf::from("thumbs").join(format!("u_{user_id}_{}", Uuid::new_v4().simple()));
    tokio::fs::create_dir_all(&tmp_dir).await?;
    let raw_path = tmp_dir.join("raw.jpg");
    let norm_path = tmp_dir.join("norm.jpg");

    let res = async {
        ctx.primary.download_media(media, &raw_path).await?;
        let raw_c = raw_path.clone();
        let norm_c = norm_path.clone();
        tokio::task::spawn_blocking(move || normalize_thumbnail_jpeg(&raw_c, &norm_c, 320))
            .await??;
        let bytes = tokio::fs::read(&norm_path).await?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        ctx.db
            .set_user_field(user_id, "thumb_b64", bson::Bson::String(b64))
            .await?;
        ctx.db
            .set_user_field(
                user_id,
                "file_id",
                bson::Bson::String("custom_thumb".to_string()),
            )
            .await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;

    let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
    res
}

/// Decodes `thumb_b64` to a temp file and uploads it to Telegram so it can be attached or previewed.
pub async fn upload_b64_thumbnail(ctx: &BotContext, b64: &str) -> Result<Option<Uploaded>> {
    let bytes = match base64::engine::general_purpose::STANDARD.decode(b64) {
        Ok(b) if !b.is_empty() => b,
        _ => return Ok(None),
    };
    let tmp_path = std::env::temp_dir().join(format!("thumb_{}.jpg", Uuid::new_v4().simple()));
    tokio::fs::write(&tmp_path, bytes).await?;
    let uploaded = ctx.primary.upload_file(&tmp_path).await;
    let _ = tokio::fs::remove_file(&tmp_path).await;
    Ok(Some(uploaded?))
}
