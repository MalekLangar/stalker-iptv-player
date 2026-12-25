use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::OnceLock;
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedChannel {
    pub raw_name: String,
    pub normalized_name: String,
    pub tokens: Vec<String>,
    pub sorted_tokens: Vec<String>,
    pub sorted_key: String,
    pub compact: String,
    pub digits_sig: String,
    pub timeshift: i32,
    pub lang_family: String,
    pub region_tag: Option<String>,
    pub advertised_res: Option<i64>,
    pub is_backup_tag: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TagRule {
    pub(crate) tag: &'static str,
    pub(crate) lang: &'static str,
    pub(crate) region: Option<&'static str>,
}

/// Ordered longest/most-specific first where ambiguity could arise.
const LEADING_REGION_LANG_TAGS: &[TagRule] = &[
    // Generic language families (region_tag = None)
    TagRule { tag: "arabic", lang: "ar", region: None },
    TagRule { tag: "arab", lang: "ar", region: None },
    TagRule { tag: "ar", lang: "ar", region: None },
    TagRule { tag: "french", lang: "fr", region: None },
    TagRule { tag: "english", lang: "en", region: None },
    TagRule { tag: "en", lang: "en", region: None },
    TagRule { tag: "spanish", lang: "es", region: None },
    TagRule { tag: "german", lang: "de", region: None },
    TagRule { tag: "italian", lang: "it", region: None },
    TagRule { tag: "portuguese", lang: "pt", region: None },
    TagRule { tag: "turkish", lang: "tr", region: None },
    // Arabic regions
    TagRule { tag: "tunisia", lang: "ar", region: Some("tn") },
    TagRule { tag: "tunis", lang: "ar", region: Some("tn") },
    TagRule { tag: "tn", lang: "ar", region: Some("tn") },
    TagRule { tag: "tun", lang: "ar", region: Some("tn") },
    TagRule { tag: "morocco", lang: "ar", region: Some("ma") },
    TagRule { tag: "maroc", lang: "ar", region: Some("ma") },
    TagRule { tag: "ma", lang: "ar", region: Some("ma") },
    TagRule { tag: "mar", lang: "ar", region: Some("ma") },
    TagRule { tag: "algeria", lang: "ar", region: Some("dz") },
    TagRule { tag: "algerie", lang: "ar", region: Some("dz") },
    TagRule { tag: "dz", lang: "ar", region: Some("dz") },
    TagRule { tag: "alg", lang: "ar", region: Some("dz") },
    TagRule { tag: "egypt", lang: "ar", region: Some("eg") },
    TagRule { tag: "eg", lang: "ar", region: Some("eg") },
    TagRule { tag: "egy", lang: "ar", region: Some("eg") },
    TagRule { tag: "saudi", lang: "ar", region: Some("sa") },
    TagRule { tag: "ksa", lang: "ar", region: Some("sa") },
    TagRule { tag: "sa", lang: "ar", region: Some("sa") },
    TagRule { tag: "uae", lang: "ar", region: Some("ae") },
    TagRule { tag: "ae", lang: "ar", region: Some("ae") },
    TagRule { tag: "qatar", lang: "ar", region: Some("qa") },
    TagRule { tag: "qa", lang: "ar", region: Some("qa") },
    TagRule { tag: "iraq", lang: "ar", region: Some("iq") },
    TagRule { tag: "iq", lang: "ar", region: Some("iq") },
    TagRule { tag: "lebanon", lang: "ar", region: Some("lb") },
    TagRule { tag: "lb", lang: "ar", region: Some("lb") },
    TagRule { tag: "jordan", lang: "ar", region: Some("jo") },
    TagRule { tag: "jo", lang: "ar", region: Some("jo") },
    TagRule { tag: "syria", lang: "ar", region: Some("sy") },
    TagRule { tag: "sy", lang: "ar", region: Some("sy") },
    TagRule { tag: "libya", lang: "ar", region: Some("ly") },
    TagRule { tag: "ly", lang: "ar", region: Some("ly") },
    TagRule { tag: "kuwait", lang: "ar", region: Some("kw") },
    TagRule { tag: "kw", lang: "ar", region: Some("kw") },
    TagRule { tag: "oman", lang: "ar", region: Some("om") },
    TagRule { tag: "om", lang: "ar", region: Some("om") },
    TagRule { tag: "bahrain", lang: "ar", region: Some("bh") },
    TagRule { tag: "bh", lang: "ar", region: Some("bh") },
    TagRule { tag: "palestine", lang: "ar", region: Some("ps") },
    TagRule { tag: "ps", lang: "ar", region: Some("ps") },
    // French regions
    TagRule { tag: "france", lang: "fr", region: Some("fr") },
    TagRule { tag: "fr", lang: "fr", region: Some("fr") },
    TagRule { tag: "belgium", lang: "fr", region: Some("be") },
    TagRule { tag: "belgique", lang: "fr", region: Some("be") },
    TagRule { tag: "be", lang: "fr", region: Some("be") },
    TagRule { tag: "suisse", lang: "fr", region: Some("ch") },
    TagRule { tag: "swiss", lang: "fr", region: Some("ch") },
    TagRule { tag: "ch", lang: "fr", region: Some("ch") },
    // English regions
    TagRule { tag: "united kingdom", lang: "en", region: Some("uk") },
    TagRule { tag: "uk", lang: "en", region: Some("uk") },
    TagRule { tag: "gb", lang: "en", region: Some("uk") },
    TagRule { tag: "usa", lang: "en", region: Some("us") },
    TagRule { tag: "us", lang: "en", region: Some("us") },
    TagRule { tag: "canada", lang: "en", region: Some("ca") },
    TagRule { tag: "ca", lang: "en", region: Some("ca") },
    TagRule { tag: "ireland", lang: "en", region: Some("ie") },
    TagRule { tag: "ie", lang: "en", region: Some("ie") },
    TagRule { tag: "australia", lang: "en", region: Some("au") },
    TagRule { tag: "au", lang: "en", region: Some("au") },
    TagRule { tag: "nz", lang: "en", region: Some("nz") },
    TagRule { tag: "india", lang: "en", region: Some("in") },
    TagRule { tag: "in", lang: "en", region: Some("in") },
    // Other European / global regions
    TagRule { tag: "germany", lang: "de", region: Some("de") },
    TagRule { tag: "de", lang: "de", region: Some("de") },
    TagRule { tag: "ger", lang: "de", region: Some("de") },
    TagRule { tag: "austria", lang: "de", region: Some("at") },
    TagRule { tag: "at", lang: "de", region: Some("at") },
    TagRule { tag: "spain", lang: "es", region: Some("es") },
    TagRule { tag: "es", lang: "es", region: Some("es") },
    TagRule { tag: "esp", lang: "es", region: Some("es") },
    TagRule { tag: "mexico", lang: "es", region: Some("mx") },
    TagRule { tag: "mx", lang: "es", region: Some("mx") },
    TagRule { tag: "argentina", lang: "es", region: Some("ar_es") },
    TagRule { tag: "italy", lang: "it", region: Some("it") },
    TagRule { tag: "it", lang: "it", region: Some("it") },
    TagRule { tag: "ita", lang: "it", region: Some("it") },
    TagRule { tag: "portugal", lang: "pt", region: Some("pt") },
    TagRule { tag: "pt", lang: "pt", region: Some("pt") },
    TagRule { tag: "brazil", lang: "pt", region: Some("br") },
    TagRule { tag: "brasil", lang: "pt", region: Some("br") },
    TagRule { tag: "br", lang: "pt", region: Some("br") },
    TagRule { tag: "netherlands", lang: "nl", region: Some("nl") },
    TagRule { tag: "nl", lang: "nl", region: Some("nl") },
    TagRule { tag: "turkey", lang: "tr", region: Some("tr") },
    TagRule { tag: "tr", lang: "tr", region: Some("tr") },
    TagRule { tag: "tur", lang: "tr", region: Some("tr") },
    TagRule { tag: "poland", lang: "pl", region: Some("pl") },
    TagRule { tag: "pl", lang: "pl", region: Some("pl") },
    TagRule { tag: "russia", lang: "ru", region: Some("ru") },
    TagRule { tag: "ru", lang: "ru", region: Some("ru") },
    TagRule { tag: "greece", lang: "el", region: Some("gr") },
    TagRule { tag: "gr", lang: "el", region: Some("gr") },
    TagRule { tag: "romania", lang: "ro", region: Some("ro") },
    TagRule { tag: "ro", lang: "ro", region: Some("ro") },
    TagRule { tag: "sweden", lang: "sv", region: Some("se") },
    TagRule { tag: "se", lang: "sv", region: Some("se") },
    TagRule { tag: "norway", lang: "no", region: Some("no") },
    TagRule { tag: "no", lang: "no", region: Some("no") },
    TagRule { tag: "denmark", lang: "da", region: Some("dk") },
    TagRule { tag: "dk", lang: "da", region: Some("dk") },
    TagRule { tag: "finland", lang: "fi", region: Some("fi") },
    TagRule { tag: "fi", lang: "fi", region: Some("fi") },
    TagRule { tag: "pakistan", lang: "ur", region: Some("pk") },
    TagRule { tag: "pk", lang: "ur", region: Some("pk") },
];

const NOISE_TOKENS: &[&str] = &[
    "4k", "8k", "uhd", "fhd", "fullhd", "full", "hd", "sd", "2160p", "2160", "1080p", "1080i",
    "1080", "720p", "720", "576p", "576", "480p", "480", "hevc", "h265", "h264", "x265", "x264",
    "avc", "hdr", "hdr10", "dolby", "atmos", "fps", "raw", "vip", "multi", "sub", "dub", "lq",
    "hq", "lqhd", "hqhd", "fhd50", "hd50", "uhd4k", "live", "feed", "stream", "iptv", "sat",
    "dvb", "ott", "web", "rip", "cam", "backup", "bk", "bkp", "bak", "bck", "fallback", "mirror",
    "alt", "secondary",
];

const BACKUP_TOKENS: &[&str] = &[
    "backup", "bk", "bkp", "bak", "bck", "fallback", "mirror", "alt", "secondary",
];

pub(crate) fn leading_delim_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Matches: "[TN] ...", "(FR) ...", "TN | ...", "AR: ...", "UK - ...", "BE/..."
        Regex::new(
            r"^\s*(?:\[([a-z]{2,14})\]|\(([a-z]{2,14})\)|([a-z]{2,14})\s*[|:/\-–—]\s*)\s*",
        )
        .expect("valid leading tag regex")
    })
}

pub(crate) fn leading_word_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Fallback for raw_group like "TN Sports", "FR Cinema", "AR General"
        Regex::new(r"^\s*([a-z]{2,14})\b").expect("valid group tag regex")
    })
}

fn timeshift_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Matches +1, +2, +3, +24 (optionally followed by h/hr/hrs or wrapped in parens/brackets)
        // Must NOT match brand '+' like "Canal+" or "Canal+ 1" (space after '+').
        // Uses plain capture groups (no look-around, since Rust `regex` forbids look-around).
        Regex::new(r"(^|[\s(\[a-z0-9])\+(24|1|2|3)(?:hrs?|h)?($|[\s)\],|/\-])")
            .expect("valid timeshift regex")
    })
}

pub(crate) fn codec_dot_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\bh\.26([45])\b").expect("valid codec dot regex"))
}

fn fps_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{2,3}fps$").expect("valid fps regex"))
}

fn res_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(2160|1080|720|576|480)[pi]?\d{0,2}$").expect("valid res regex"))
}

pub(crate) fn is_noise_token(token: &str) -> bool {
    NOISE_TOKENS.contains(&token)
        || fps_token_re().is_match(token)
        || res_token_re().is_match(token)
}

pub(crate) fn lookup_tag(candidate: &str) -> Option<TagRule> {
    let trimmed = candidate.trim();
    LEADING_REGION_LANG_TAGS
        .iter()
        .copied()
        .find(|rule| rule.tag == trimmed)
}

/// Step 1: NFD fold, strip combining marks, and lowercase.
pub fn fold_nfd(input: &str) -> String {
    input
        .nfd()
        .filter(|c| !is_combining_mark(*c))
        .collect::<String>()
        .to_lowercase()
}

/// Step 2: Extract `(lang_family, region_tag, stripped_name)`.
/// First inspects leading delimited tag in `folded_name`; if absent, checks `folded_group`.
fn extract_lang_and_region(
    folded_name: &str,
    folded_group: &str,
) -> (String, Option<String>, String) {
    let re = leading_delim_tag_re();
    let mut working = folded_name;
    let mut lang_family = String::new();
    let mut region_tag: Option<String> = None;

    // Strip up to two leading delimited tags (e.g. "AR | TN | Watania 1") keeping the most specific region.
    for _ in 0..2 {
        let Some(caps) = re.captures(working) else {
            break;
        };
        let matched_tag = caps
            .get(1)
            .or_else(|| caps.get(2))
            .or_else(|| caps.get(3))
            .map(|m| m.as_str());
        let Some(tag_str) = matched_tag else {
            break;
        };
        let Some(rule) = lookup_tag(tag_str) else {
            break;
        };
        if lang_family.is_empty() {
            lang_family = rule.lang.to_string();
        }
        if let Some(r) = rule.region {
            region_tag = Some(r.to_string());
            lang_family = rule.lang.to_string();
        }
        let end = caps.get(0).map(|m| m.end()).unwrap_or(0);
        working = &working[end..];
    }

    if lang_family.is_empty() && !folded_group.trim().is_empty() {
        if let Some(caps) = re.captures(folded_group) {
            if let Some(tag_str) = caps
                .get(1)
                .or_else(|| caps.get(2))
                .or_else(|| caps.get(3))
                .map(|m| m.as_str())
            {
                if let Some(rule) = lookup_tag(tag_str) {
                    lang_family = rule.lang.to_string();
                    region_tag = rule.region.map(ToOwned::to_owned);
                }
            }
        }
        if lang_family.is_empty() {
            if let Some(caps) = leading_word_tag_re().captures(folded_group) {
                if let Some(rule) = caps.get(1).and_then(|m| lookup_tag(m.as_str())) {
                    lang_family = rule.lang.to_string();
                    region_tag = rule.region.map(ToOwned::to_owned);
                }
            }
        }
    }

    (lang_family, region_tag, working.to_string())
}

/// Step 3a: Extract timeshift (+1, +2, +3, +24) BEFORE converting brand '+' to ' plus '.
fn extract_timeshift(input: &str) -> (i32, String) {
    let re = timeshift_re();
    if let Some(caps) = re.captures(input) {
        if let (Some(full), Some(num_cap), Some(trail)) = (caps.get(0), caps.get(2), caps.get(3)) {
            if let Ok(hours) = num_cap.as_str().parse::<i32>() {
                let lead_end = caps.get(1).map(|m| m.end()).unwrap_or(full.start());
                let mut cleaned = String::with_capacity(input.len());
                cleaned.push_str(&input[..lead_end]);
                cleaned.push(' ');
                cleaned.push_str(&input[trail.start()..]);
                return (hours, cleaned);
            }
        }
    }
    (0, input.to_string())
}

/// Step 4: Extract advertised resolution and backup flag from pre-stripped tokens.
fn extract_advertised_res_and_backup(text: &str) -> (Option<i64>, bool) {
    let mut best_res: Option<i64> = None;
    let mut is_backup = false;

    for raw_tok in text.split(|c: char| !c.is_alphanumeric()) {
        if raw_tok.is_empty() {
            continue;
        }
        if BACKUP_TOKENS.contains(&raw_tok) {
            is_backup = true;
        }
        let detected = if raw_tok == "4k"
            || raw_tok == "uhd"
            || raw_tok == "uhd4k"
            || raw_tok == "2160"
            || raw_tok.starts_with("2160p")
        {
            Some(2160)
        } else if raw_tok == "fhd"
            || raw_tok == "fullhd"
            || raw_tok == "fhd50"
            || raw_tok == "1080"
            || raw_tok.starts_with("1080p")
            || raw_tok.starts_with("1080i")
        {
            Some(1080)
        } else if raw_tok == "hd"
            || raw_tok == "hd50"
            || raw_tok == "hqhd"
            || raw_tok == "lqhd"
            || raw_tok == "720"
            || raw_tok.starts_with("720p")
        {
            Some(720)
        } else if raw_tok == "sd"
            || raw_tok == "576"
            || raw_tok == "480"
            || raw_tok.starts_with("576p")
            || raw_tok.starts_with("480p")
        {
            Some(480)
        } else {
            None
        };
        if let Some(res) = detected {
            best_res = Some(best_res.map_or(res, |cur| cur.max(res)));
        }
    }

    (best_res, is_backup)
}

fn normalize_word_or_number(token: &str) -> String {
    match token {
        "sports" => "sport".to_string(),
        "movies" => "movie".to_string(),
        "one" => "1".to_string(),
        "two" => "2".to_string(),
        "three" => "3".to_string(),
        "four" => "4".to_string(),
        "five" => "5".to_string(),
        "six" => "6".to_string(),
        "seven" => "7".to_string(),
        "eight" => "8".to_string(),
        "nine" => "9".to_string(),
        "ten" => "10".to_string(),
        _ => {
            if token.chars().all(|c| c.is_ascii_digit()) {
                let trimmed = token.trim_start_matches('0');
                if trimmed.is_empty() {
                    "0".to_string()
                } else {
                    trimmed.to_string()
                }
            } else {
                token.to_string()
            }
        }
    }
}

fn extract_digits_sig(tokens: &[String]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for tok in tokens {
        let mut run = String::new();
        for ch in tok.chars() {
            if ch.is_ascii_digit() {
                run.push(ch);
            } else if !run.is_empty() {
                let trimmed = run.trim_start_matches('0');
                parts.push(if trimmed.is_empty() {
                    "0".to_string()
                } else {
                    trimmed.to_string()
                });
                run.clear();
            }
        }
        if !run.is_empty() {
            let trimmed = run.trim_start_matches('0');
            parts.push(if trimmed.is_empty() {
                "0".to_string()
            } else {
                trimmed.to_string()
            });
        }
    }
    parts.join(",")
}

/// Normalizes a channel in the strict required order:
/// 1. NFD fold & strip combining marks
/// 2. Extract `lang_family` & `region_tag` from `raw_name` (fallback `raw_group`)
/// 3. Extract `timeshift` (+1/+2/+3/+24) BEFORE converting brand `+` (e.g. `Canal+`) to ` plus `
/// 4. Extract `advertised_res` and `is_backup_tag`
/// 5. Strip quality/codec/noise tokens (strip `tv` only if token_count > 2)
/// 6. Normalize `sports->sport`, `movies->movie`, `one..ten->1..10`, trim leading zeros
/// 7. Extract ordered `digits_sig` LAST
pub fn normalize_channel(raw_name: &str, raw_group: &str) -> NormalizedChannel {
    // 1. NFD fold & strip combining marks
    let folded_name = fold_nfd(raw_name);
    let folded_group = fold_nfd(raw_group);

    // 2. Extract lang_family & region_tag from raw_name (fallback raw_group)
    let (lang_family, region_tag, name_no_prefix) =
        extract_lang_and_region(&folded_name, &folded_group);

    // 3a. Extract timeshift (+1/+2/+3/+24) BEFORE brand '+' -> ' plus '
    let (timeshift, name_no_ts) = extract_timeshift(&name_no_prefix);

    // 3b. Convert remaining brand '+' (e.g. Canal+, Disney+) to ' plus '
    let with_plus_words = name_no_ts.replace('+', " plus ");

    // Collapse dotted codec spellings like h.265 -> h265 so "265" is not leaked into digits_sig
    let codec_collapsed = codec_dot_re().replace_all(&with_plus_words, "h26$1");

    // 4. Extract advertised_res & is_backup_tag
    let (advertised_res, is_backup_tag) = extract_advertised_res_and_backup(&codec_collapsed);

    // 5. Tokenize and strip quality/codec/noise tokens
    let mut tokens: Vec<String> = codec_collapsed
        .split(|c: char| !c.is_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .filter(|tok| !NOISE_TOKENS.contains(tok))
        .filter(|tok| !fps_token_re().is_match(tok))
        .filter(|tok| !res_token_re().is_match(tok))
        .map(normalize_word_or_number)
        .collect();

    // Strip 'tv' ONLY if token_count > 2
    if tokens.len() > 2 {
        let candidate_without_tv: Vec<String> =
            tokens.iter().filter(|t| t.as_str() != "tv").cloned().collect();
        if !candidate_without_tv.is_empty() {
            tokens = candidate_without_tv;
        }
    }

    // 7. Extract ordered digits_sig LAST
    let digits_sig = extract_digits_sig(&tokens);

    let normalized_name = tokens.join(" ");
    let compact = tokens.join("");

    let mut dedup_sorted: BTreeSet<String> = BTreeSet::new();
    for t in &tokens {
        dedup_sorted.insert(t.clone());
    }
    let sorted_tokens: Vec<String> = dedup_sorted.into_iter().collect();
    let sorted_key = sorted_tokens.join(" ");

    NormalizedChannel {
        raw_name: raw_name.to_string(),
        normalized_name,
        tokens,
        sorted_tokens,
        sorted_key,
        compact,
        digits_sig,
        timeshift,
        lang_family,
        region_tag,
        advertised_res,
        is_backup_tag,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_bein_variants_equally() {
        let a = normalize_channel("beIN Sports 1 4K H265 50FPS", "AR Sports");
        let b = normalize_channel("beIN Sport 01 FHD", "AR Sports");
        assert_eq!(a.normalized_name, "bein sport 1");
        assert_eq!(b.normalized_name, "bein sport 1");
        assert_eq!(a.digits_sig, "1");
        assert_eq!(b.digits_sig, "1");
        assert_eq!(a.advertised_res, Some(2160));
        assert_eq!(b.advertised_res, Some(1080));
        assert_eq!(a.lang_family, "ar");
        assert_eq!(a.region_tag, None);
    }

    #[test]
    fn preserves_brand_plus_and_extracts_timeshift_first() {
        let canal_sport = normalize_channel("FR | Canal+ Sport", "");
        assert_eq!(canal_sport.normalized_name, "canal plus sport");
        assert_eq!(canal_sport.timeshift, 0);
        assert_eq!(canal_sport.lang_family, "fr");
        assert_eq!(canal_sport.region_tag.as_deref(), Some("fr"));

        let bbc_one = normalize_channel("UK | BBC One", "");
        let bbc_plus1 = normalize_channel("UK | BBC One +1", "");
        assert_eq!(bbc_one.normalized_name, "bbc 1");
        assert_eq!(bbc_one.timeshift, 0);
        assert_eq!(bbc_plus1.normalized_name, "bbc 1");
        assert_eq!(bbc_plus1.timeshift, 1);
    }

    #[test]
    fn strips_tv_only_when_more_than_two_tokens() {
        let two = normalize_channel("Sky TV", "");
        assert_eq!(two.tokens, vec!["sky", "tv"]);

        let three = normalize_channel("beIN Sports 1 TV", "");
        assert_eq!(three.tokens, vec!["bein", "sport", "1"]);
    }

    #[test]
    fn strips_combining_marks_and_detects_backup() {
        let folded = normalize_channel("FR | Téléfoot 1 Backup", "");
        assert_eq!(folded.normalized_name, "telefoot 1");
        assert!(folded.is_backup_tag);
        assert_eq!(folded.digits_sig, "1");
    }

    #[test]
    fn extracts_region_tags_and_group_fallback() {
        let tn = normalize_channel("TN | Watania 1", "");
        assert_eq!(tn.lang_family, "ar");
        assert_eq!(tn.region_tag.as_deref(), Some("tn"));

        let ar = normalize_channel("AR | Watania 1", "");
        assert_eq!(ar.lang_family, "ar");
        assert_eq!(ar.region_tag, None);

        let fallback = normalize_channel("Eurosport 1", "FR | Sports");
        assert_eq!(fallback.lang_family, "fr");
        assert_eq!(fallback.region_tag.as_deref(), Some("fr"));
    }
}
