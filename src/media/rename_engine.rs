use regex::Regex;
use std::sync::OnceLock;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedMediaName {
    pub title: String,
    pub season: Option<String>,
    pub episode: Option<String>,
    pub quality: Option<String>,
    pub audio: Option<String>,
    pub codec: Option<String>,
    pub extension: String,
}

fn season_ep_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\bS(\d{1,2})\s*E(\d{1,4})\b").expect("valid season/ep regex")
    })
}

fn ep_only_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:\bEP?\s*[-_.]?\s*(\d{1,4})\b|\s-\s(\d{1,4})\b)")
            .expect("valid ep regex")
    })
}

fn quality_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(2160p|1080p|720p|480p|360p|4k)\b").expect("valid quality")
    })
}

fn codec_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(x264|x265|hevc|h\.?264|h\.?265|av1|10bit)\b").expect("valid codec")
    })
}

fn audio_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(dual[\s._-]?audio|multi[\s._-]?audio|sub|dub|eng|jpn|hin|tam|tel)\b")
            .expect("valid audio")
    })
}

/// Parses common anime/movie/TV release filenames into structured tokens.
pub fn parse_filename(filename: &str) -> ParsedMediaName {
    let (stem, extension) = match filename.rsplit_once('.') {
        Some((s, e)) if !e.is_empty() && e.len() <= 8 => {
            (s, format!(".{}", e.to_ascii_lowercase()))
        }
        _ => (filename, String::new()),
    };

    let mut season = None;
    let mut episode = None;
    if let Some(cap) = season_ep_re().captures(stem) {
        season = cap
            .get(1)
            .map(|m| format!("{:02}", m.as_str().parse::<u32>().unwrap_or(1)));
        episode = cap
            .get(2)
            .map(|m| format!("{:02}", m.as_str().parse::<u32>().unwrap_or(1)));
    } else if let Some(cap) = ep_only_re().captures(stem) {
        let ep_raw = cap.get(1).or_else(|| cap.get(2)).map(|m| m.as_str());
        episode = ep_raw.map(|s| format!("{:02}", s.parse::<u32>().unwrap_or(1)));
    }

    let quality = quality_re()
        .find(stem)
        .map(|m| m.as_str().to_ascii_lowercase());
    let codec = codec_re()
        .find(stem)
        .map(|m| m.as_str().to_ascii_uppercase());
    let audio = audio_re()
        .find(stem)
        .map(|m| m.as_str().replace(['.', '_'], " "));

    let cleaned_title = stem
        .replace(['.', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    ParsedMediaName {
        title: cleaned_title,
        season,
        episode,
        quality,
        audio,
        codec,
        extension,
    }
}

/// Formats a user rename template (`{title}`, `{season}`, `{episode}`, `{quality}`, `{audio}`, `{codec}`)
/// and strips path traversal / OS-invalid characters.
pub fn apply_template(template: &str, parsed: &ParsedMediaName) -> String {
    let rendered = template
        .replace("{title}", &parsed.title)
        .replace("{season}", parsed.season.as_deref().unwrap_or("01"))
        .replace("{episode}", parsed.episode.as_deref().unwrap_or("01"))
        .replace("{quality}", parsed.quality.as_deref().unwrap_or("HD"))
        .replace("{audio}", parsed.audio.as_deref().unwrap_or("Sub"))
        .replace("{codec}", parsed.codec.as_deref().unwrap_or("x264"));

    let sanitized = sanitize_filename(&rendered);
    if !parsed.extension.is_empty() && !sanitized.to_ascii_lowercase().ends_with(&parsed.extension)
    {
        format!("{sanitized}{}", parsed.extension)
    } else {
        sanitized
    }
}

pub fn sanitize_filename(name: &str) -> String {
    // Strip any directory prefix first to neutralize path traversal (e.g. "../../foo")
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| match c {
            ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => ' ',
            other => other,
        })
        .collect();
    let trimmed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let no_dots = trimmed
        .replace("..", "")
        .trim_matches(|c: char| c == '.' || c.is_whitespace())
        .to_string();
    if no_dots.is_empty() {
        "renamed_file".to_string()
    } else {
        no_dots
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_applies_rename_template_safely() {
        let parsed = parse_filename("Solo.Leveling.S02E05.1080p.HEVC.Dual.Audio.mkv");
        assert_eq!(parsed.season.as_deref(), Some("02"));
        assert_eq!(parsed.episode.as_deref(), Some("05"));
        assert_eq!(parsed.quality.as_deref(), Some("1080p"));
        assert_eq!(parsed.codec.as_deref(), Some("HEVC"));
        assert_eq!(parsed.extension, ".mkv");

        let out = apply_template("S{season}E{episode} [{quality}] {codec}", &parsed);
        assert_eq!(out, "S02E05 [1080p] HEVC.mkv");
    }

    #[test]
    fn sanitizes_path_traversal_and_invalid_chars() {
        assert_eq!(sanitize_filename("../../evil:name?.mkv"), "evil name .mkv");
    }
}
