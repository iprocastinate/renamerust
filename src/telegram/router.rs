/// Parsed Telegram command extracted from a message text (`/` prefix, optional `@botname`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand<'a> {
    pub name: &'a str,
    pub args: &'a str,
}

pub fn parse_command(text: &str) -> Option<ParsedCommand<'_>> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix('/')?;
    let (head, args) = match rest.split_once(char::is_whitespace) {
        Some((h, a)) => (h, a.trim()),
        None => (rest, ""),
    };
    let name = head.split('@').next().unwrap_or("");
    if name.is_empty() {
        return None;
    }
    Some(ParsedCommand { name, args })
}

/// Complete domain routing target for all 58 AutoRename commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandRoute {
    Start,
    Ping,
    TransferDiag,
    TransferBench,
    AdminMode,
    Update,
    Restart,
    Jobs,
    AddAdmin,
    RemoveAdmin,
    AdminsList,
    CheckChannels,
    Metrics,
    AutoDel,
    Ban,
    Unban,
    BanList,
    Broadcast,
    AddFsub,
    RemFsub,
    FsubList,
    ReqFsub,
    AddPremium,
    RemovePremium,
    PremiumList,
    StringSession,
    Shortener,
    GenToken,
    Stats,
    AddToken,
    RemToken,
    SetToken,
    ResetToken,
    TokenBalance,
    WorkerPooling,
    AutoThumb,
    UserInfo,
    Format,
    DelFormat,
    ViewFormat,
    SetMedia,
    SetSource,
    Leaderboard,
    GetThumb,
    Thumb,
    DelThumb,
    Caption,
    DelCaption,
    IntroSub,
    Metadata,
    MediaInfo,
    PdfPanel,
    SetPdfRemove,
    BannerPlace,
    AddPdf,
    PdfExtract,
    Queue,
    Cancel,
    Mode,
}

impl CommandRoute {
    pub fn resolve(cmd: &str) -> Option<Self> {
        match cmd.to_ascii_lowercase().as_str() {
            "start" => Some(Self::Start),
            "ping" => Some(Self::Ping),
            "transferdiag" | "diag" => Some(Self::TransferDiag),
            "transferbench" | "bench" => Some(Self::TransferBench),
            "admin_mode" => Some(Self::AdminMode),
            "update" => Some(Self::Update),
            "restart" => Some(Self::Restart),
            "jobs" => Some(Self::Jobs),
            "add_admin" | "addadmin" => Some(Self::AddAdmin),
            "remove_admin" | "remadmin" | "deladmin" => Some(Self::RemoveAdmin),
            "admins_list" | "adminlist" | "admins" => Some(Self::AdminsList),
            "check_channels" => Some(Self::CheckChannels),
            "metrics" => Some(Self::Metrics),
            "autodel" | "autodelete" => Some(Self::AutoDel),
            "ban" => Some(Self::Ban),
            "unban" => Some(Self::Unban),
            "banlist" | "banned_users" | "bans" => Some(Self::BanList),
            "broadcast" => Some(Self::Broadcast),
            "addfsub" => Some(Self::AddFsub),
            "remfsub" | "delfsub" => Some(Self::RemFsub),
            "fsublist" | "listfsub" | "channels" => Some(Self::FsubList),
            "reqfsub" => Some(Self::ReqFsub),
            "add_premium" | "addpremium" | "setpremium" => Some(Self::AddPremium),
            "remove_premium" | "removepremium" | "rempremium" => Some(Self::RemovePremium),
            "premiumlist" | "premlist" | "listpremium" => Some(Self::PremiumList),
            "stringsession" | "session" | "ss" => Some(Self::StringSession),
            "shortener" => Some(Self::Shortener),
            "gentoken" => Some(Self::GenToken),
            "stats" | "system" | "systerm" => Some(Self::Stats),
            "addtoken" | "add_token" => Some(Self::AddToken),
            "remtoken" | "remove_token" => Some(Self::RemToken),
            "settoken" | "set_token" => Some(Self::SetToken),
            "resettoken" | "reset_token" => Some(Self::ResetToken),
            "token" | "tokens" | "token_left" | "mytokens" | "bal" | "balance" => {
                Some(Self::TokenBalance)
            }
            "settings" | "pooling" | "workers" | "pool" => Some(Self::WorkerPooling),
            "autothumb" | "auto_thumb" => Some(Self::AutoThumb),
            "userinfo" | "id" | "info" => Some(Self::UserInfo),
            "format" => Some(Self::Format),
            "delformat" => Some(Self::DelFormat),
            "viewformat" => Some(Self::ViewFormat),
            "setmedia" => Some(Self::SetMedia),
            "set_rename_source" | "source" | "renamesource" | "set_rename" | "set_source"
            | "setsource" => Some(Self::SetSource),
            "leaderboard" => Some(Self::Leaderboard),
            "get_thumb" | "gthumb" => Some(Self::GetThumb),
            "thumb" | "thumbnail" | "set_thumb" | "setthumb" | "sthumb" | "set_thumbnail"
            | "setthumbnail" | "view_thumb" | "viewthumb" | "vthumb" | "showthumb" | "mythumb"
            | "view_thumbnail" | "viewthumbnail" => Some(Self::Thumb),
            "del_thumb" | "delthumb" | "dthumb" | "del_thumbnail" | "delthumbnail"
            | "removethumb" | "rmthumb" | "clear_thumb" => Some(Self::DelThumb),
            "cap" | "caption" | "set_caption" | "setcap" | "scaption" | "set_cap"
            | "setcaption" | "see_caption" | "viewcap" | "view_cap" | "viewcaption"
            | "view_caption" | "mycaption" | "mycap" => Some(Self::Caption),
            "delcap" | "del_cap" | "delcaption" | "del_caption" | "removecaption" | "rmcap"
            | "clear_caption" | "clear_cap" => Some(Self::DelCaption),
            "introsub" | "intro_sub" | "intro" => Some(Self::IntroSub),
            "metadata" | "meta" => Some(Self::Metadata),
            "mediainfo" | "media_info" | "mi" => Some(Self::MediaInfo),
            "pdf_panel" | "pdftools" | "pdftool" | "modepdf" | "pdfmode" | "pdf_mode" => {
                Some(Self::PdfPanel)
            }
            "set_pdf_remove" | "setpdfremove" | "pdf_remove" => Some(Self::SetPdfRemove),
            "banner_place" => Some(Self::BannerPlace),
            "addpdf" => Some(Self::AddPdf),
            "pdf_extract" => Some(Self::PdfExtract),
            "queue" => Some(Self::Queue),
            "cancel" | "cancal" => Some(Self::Cancel),
            "mode" | "renamemode" => Some(Self::Mode),
            _ => None,
        }
    }
}

/// Complete domain routing target for AutoRename inline callback payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackRoute {
    Home,
    About,
    PremiumX,
    Close,
    CloseMsg,
    AdminModeToggle,
    AdminStatusNoop,
    RestartConfirm,
    RestartCancel,
    AdminPanel,
    AutoDel,
    BanPanel,
    Broadcast,
    ForceSub,
    PremiumPanel,
    SessionPanel,
    ShortenerPanel,
    StatsPanel,
    TokenPanel,
    WorkerPool,
    AutoThumb,
    Format,
    Leaderboard,
    ThumbCaption,
    IntroSub,
    Metadata,
    PdfTools,
    Queue,
    CancelJob,
    RefreshJob,
    RenameMode,
}

impl CallbackRoute {
    pub fn resolve(data: &str) -> Option<Self> {
        match data {
            "home" => Some(Self::Home),
            "about" => Some(Self::About),
            "premiumx" => Some(Self::PremiumX),
            "close" => Some(Self::Close),
            "close_msg" | "close_data" => Some(Self::CloseMsg),
            "ignore_admin_status" => Some(Self::AdminStatusNoop),
            "toggle_admin_mode" => Some(Self::AdminModeToggle),
            "sys_restart_confirm" => Some(Self::RestartConfirm),
            "sys_restart_cancel" => Some(Self::RestartCancel),
            "fsub_close" => Some(Self::ForceSub),
            "close_bcast" => Some(Self::Broadcast),
            "noop_ban" => Some(Self::BanPanel),
            _ if data.starts_with("admin:") => Some(Self::AdminPanel),
            _ if data.starts_with("autodel:") => Some(Self::AutoDel),
            _ if data.starts_with("ban:") || data.starts_with("banlist_p") => Some(Self::BanPanel),
            _ if data.starts_with("pause_bcast:")
                || data.starts_with("resume_bcast:")
                || data.starts_with("cancel_bcast:") =>
            {
                Some(Self::Broadcast)
            }
            _ if data.starts_with("fsub:") => Some(Self::ForceSub),
            _ if data.starts_with("premium:") => Some(Self::PremiumPanel),
            _ if data.starts_with("ss:") => Some(Self::SessionPanel),
            _ if data.starts_with("short") => Some(Self::ShortenerPanel),
            _ if data.starts_with("stats") => Some(Self::StatsPanel),
            _ if data.starts_with("token:") => Some(Self::TokenPanel),
            _ if data.starts_with("pool:") => Some(Self::WorkerPool),
            _ if data.starts_with("autothumb_") || data.starts_with("thumb_engine_") => {
                Some(Self::AutoThumb)
            }
            _ if data.starts_with("del_fmt_btn:")
                || data.starts_with("setmedia_")
                || data.starts_with("setsource_") =>
            {
                Some(Self::Format)
            }
            _ if data.starts_with("lb_") => Some(Self::Leaderboard),
            _ if data.starts_with("del_thumb_btn:") || data.starts_with("del_cap_btn:") => {
                Some(Self::ThumbCaption)
            }
            _ if data.starts_with("itro:") || data.starts_with("introsub_") => {
                Some(Self::IntroSub)
            }
            _ if data.starts_with("meta_") => Some(Self::Metadata),
            _ if data.starts_with("pdf_") => Some(Self::PdfTools),
            _ if data.starts_with("refresh_queue:") || data.starts_with("copy_code:") => {
                Some(Self::Queue)
            }
            _ if data.starts_with("cancel_") || data.starts_with("ref_cancel_") => {
                Some(Self::CancelJob)
            }
            _ if data.starts_with("refresh_") => Some(Self::RefreshJob),
            _ if data.starts_with("rmode:") => Some(Self::RenameMode),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands_with_and_without_bot_username() {
        assert_eq!(
            parse_command("/start token_123"),
            Some(ParsedCommand {
                name: "start",
                args: "token_123"
            })
        );
        assert_eq!(
            parse_command("/ping@MyRenameBot"),
            Some(ParsedCommand {
                name: "ping",
                args: ""
            })
        );
        assert_eq!(parse_command("hello"), None);
    }

    #[test]
    fn resolves_all_core_commands_and_callbacks() {
        for (cmd, expected) in [
            ("start", CommandRoute::Start),
            ("ping", CommandRoute::Ping),
            ("diag", CommandRoute::TransferDiag),
            ("bench", CommandRoute::TransferBench),
            ("admin_mode", CommandRoute::AdminMode),
            ("addfsub", CommandRoute::AddFsub),
            ("settings", CommandRoute::WorkerPooling),
            ("autothumb", CommandRoute::AutoThumb),
            ("pdf_panel", CommandRoute::PdfPanel),
            ("introsub", CommandRoute::IntroSub),
            ("metadata", CommandRoute::Metadata),
            ("queue", CommandRoute::Queue),
            ("cancal", CommandRoute::Cancel),
            ("mode", CommandRoute::Mode),
        ] {
            assert_eq!(CommandRoute::resolve(cmd), Some(expected));
        }

        assert_eq!(
            CallbackRoute::resolve("close_msg"),
            Some(CallbackRoute::CloseMsg)
        );
        assert_eq!(
            CallbackRoute::resolve("close_data"),
            Some(CallbackRoute::CloseMsg)
        );
        assert_eq!(
            CallbackRoute::resolve("rmode:close:42"),
            Some(CallbackRoute::RenameMode)
        );
        assert_eq!(
            CallbackRoute::resolve("pdf_pan_toggle:1"),
            Some(CallbackRoute::PdfTools)
        );
        assert_eq!(
            CallbackRoute::resolve("itro:menu"),
            Some(CallbackRoute::IntroSub)
        );
        assert_eq!(CommandRoute::resolve("intro_sub"), Some(CommandRoute::IntroSub));
        assert_eq!(CommandRoute::resolve("introsub"), Some(CommandRoute::IntroSub));
        assert_eq!(
            CallbackRoute::resolve("introsub_toggle"),
            Some(CallbackRoute::IntroSub)
        );
        assert_eq!(
            CallbackRoute::resolve("introsub_set_text"),
            Some(CallbackRoute::IntroSub)
        );
        assert_eq!(
            CallbackRoute::resolve("itro:toggle"),
            Some(CallbackRoute::IntroSub)
        );
    }
}
