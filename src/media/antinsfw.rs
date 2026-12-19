/// Lightweight keyword/pattern moderation matching `plugins/systems/renamecore/antinsfw.py`.
const NSFW_KEYWORDS: &[&str] = &[
    "hentai", "xxx", "porn", "nsfw", "ecchi", "nude", "brazzers", "pornhub", "xvideos", "xnxx",
    "onlyfans", "r34", "rule34", "jav",
];

pub fn contains_nsfw(input: &str) -> bool {
    let lower = input.to_ascii_lowercase();
    NSFW_KEYWORDS.iter().any(|kw| {
        lower
            .split(|c: char| !c.is_alphanumeric())
            .any(|tok| tok == *kw)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_nsfw_tokens_without_false_positives() {
        assert!(contains_nsfw("[Sub] Sample_Hentai_EP01.mkv"));
        assert!(contains_nsfw("xxx.1080p.mp4"));
        assert!(!contains_nsfw("Attack.on.Titan.S04E01.1080p.mkv"));
        assert!(!contains_nsfw("Java.Tutorial.2026.mp4"));
    }
}
