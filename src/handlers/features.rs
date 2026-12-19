use anyhow::Result;
use grammers_client::message::{Button, ReplyMarkup};
use grammers_client::update::{CallbackQuery, Message};

use crate::db::models::UserDoc;
use crate::handlers::{BotContext, panels};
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
                let lines: Vec<String> = top
                    .iter()
                    .enumerate()
                    .map(|(i, (uid, cnt))| {
                        format!("{}. <code>{uid}</code> — <b>{cnt}</b> files", i + 1)
                    })
                    .collect();
                format!(
                    "<blockquote><b>🏆 ᴛᴏᴘ ʀᴇɴᴀᴍᴇʀs</b></blockquote>\n<blockquote>{}</blockquote>",
                    lines.join("\n")
                )
            };
            let _ = msg
                .respond(panels::html_message(body).reply_markup(panels::close_msg_buttons()))
                .await;
        }
        CommandRoute::GetThumb | CommandRoute::Thumb => {
            let has_thumb = user_doc.and_then(|u| u.file_id.as_deref()).is_some();
            let _ = msg
                .respond(
                    panels::html_message(format!(
                        "<blockquote><b>🖼 ᴄᴜsᴛᴏᴍ ᴛʜᴜᴍʙɴᴀɪʟ:</b> <code>{}</code></blockquote>\n\
                         <blockquote><i>Send or reply to a photo to update your thumbnail.</i></blockquote>",
                        if has_thumb { "Configured" } else { "Not set" }
                    ))
                    .reply_markup(panels::close_msg_buttons()),
                )
                .await;
        }
        CommandRoute::DelThumb => {
            ctx.db
                .set_user_field(user_id, "file_id", bson::Bson::Null)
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
            let kb =
                ReplyMarkup::from_buttons(&[vec![Button::data("✘ Close", b"close_msg".to_vec())]]);
            let _ = msg
                .respond(
                    panels::html_message(
                        "<blockquote><b>🏷 ᴍᴇᴛᴀᴅᴀᴛᴀ ᴇᴅɪᴛᴏʀ</b></blockquote>\n\
                         <blockquote>• FFmpeg stream metadata tagging ready.</blockquote>"
                            .to_string(),
                    )
                    .reply_markup(kb),
                )
                .await;
        }
        CommandRoute::PdfPanel => {
            let kb =
                ReplyMarkup::from_buttons(&[vec![Button::data("✘ Close", b"close_msg".to_vec())]]);
            let _ = msg
                .respond(
                    panels::html_message(
                        "<blockquote><b>📚 ᴘᴅꜰ &amp; ᴄʙᴢ ᴛᴏᴏʟs</b></blockquote>\n\
                         <blockquote>• Zip/CBZ &amp; 7z/CBR archive pipeline ready.</blockquote>"
                            .to_string(),
                    )
                    .reply_markup(kb),
                )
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
    Ok(false)
}
