use crate::channel_normalizer::{
    codec_dot_re, fold_nfd, is_noise_token, leading_delim_tag_re, leading_word_tag_re, lookup_tag,
    TagRule,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

pub const LINK_ORIGIN_AUTO_EXACT: &str = "auto_exact";
pub const LINK_ORIGIN_AUTO_SYNONYM: &str = "auto_synonym";

/// Tokens that `channel_normalizer::is_noise_token` strips for channel names,
/// but which can be meaningful in category/group labels (e.g. `Live Events`, `Web Series`).
const CATEGORY_KEEP_NOISE_TOKENS: &[&str] = &[
    "live", "web", "cam", "multi", "sub", "dub", "dolby", "atmos",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedCategory {
    pub normalized_key: String,
    pub display_name: String,
    pub region_tag: Option<String>,
    pub genre_key: Option<String>,
    pub link_origin: String,
}

fn multi_word_region_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^\s*(?:\[(united\s+kingdom)\]|\((united\s+kingdom)\)|(united\s+kingdom)(?:\s*[|:/\-–—]\s*|\b))\s*",
        )
        .expect("valid multi-word region prefix regex")
    })
}

fn trailing_bracket_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\s*(?:\[([a-z]{2,14})\]|\(([a-z]{2,14})\))\s*$")
            .expect("valid trailing bracket tag regex")
    })
}

fn trailing_multi_word_bracket_tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\s*(?:\[(united\s+kingdom)\]|\((united\s+kingdom)\))\s*$")
            .expect("valid trailing multi-word bracket tag regex")
    })
}

fn whitespace_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").expect("valid whitespace regex"))
}

fn twenty_four_seven_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\b24\s*/\s*7\b").expect("valid 24/7 regex"))
}

fn is_category_noise_token(token: &str) -> bool {
    is_noise_token(token) && !CATEGORY_KEEP_NOISE_TOKENS.contains(&token)
}

fn is_decorative_char(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        // Zero-width joiner / variation selectors / BOM
        0x200B..=0x200D
            | 0xFE00..=0xFE0F
            | 0xFEFF
            // Box drawing & block elements
            | 0x2500..=0x259F
            // Geometric shapes (includes ●, ○, ■, □, ◆, ◇, ▸, ►, ▶)
            | 0x25A0..=0x25FF
            // Miscellaneous symbols (includes ★, ☆)
            | 0x2600..=0x26FF
            // Dingbats (includes ✪, ✩, ✦, ✧)
            | 0x2700..=0x27BF
            // Supplemental arrows / symbols & pictographs / emoji (includes 0x1F1E6..=0x1F1FF regional indicator flags)
            | 0x2B00..=0x2BFF
            | 0x1F000..=0x1FAFF
            // Flag tag sequences
            | 0xE0020..=0xE007F
    )
}

/// Strips emoji flags, stars, bullets, box-drawing characters, and decorative symbols
/// while temporarily keeping structure delimiters (`[`, `]`, `(`, `)`, `|`, `:`, `-`, `/`)
/// so prefix/bracket region extraction can run cleanly.
fn strip_decorative_clutter(folded: &str) -> String {
    let mut out = String::with_capacity(folded.len());
    for c in folded.chars() {
        if is_decorative_char(c) {
            out.push(' ');
        } else {
            match c {
                '«' | '»' | '¦' => out.push('|'),
                '【' | '〔' | '『' | '「' | '《' | '〈' => out.push('['),
                '】' | '〕' | '』' | '」' | '》' | '〉' => out.push(']'),
                '[' | ']' | '(' | ')' | '|' | ':' | '-' | '–' | '—' | '/' | '+' | '.' | '\'' => {
                    out.push(c)
                }
                _ if c.is_alphanumeric() || c.is_whitespace() => out.push(c),
                _ => out.push(' '),
            }
        }
    }
    whitespace_re().replace_all(out.trim(), " ").into_owned()
}

fn rule_to_region_code(rule: TagRule) -> String {
    rule.region.unwrap_or(rule.lang).to_string()
}

/// Records a region candidate, preferring a specific country region over a generic language tag
/// (e.g. `AR | TN | Sports` and `TN | AR | Sports` both yield `tn`).
fn update_region(current: &mut Option<(String, bool)>, rule: TagRule) {
    let is_specific = rule.region.is_some();
    let code = rule_to_region_code(rule);
    match current {
        None => *current = Some((code, is_specific)),
        Some((_, false)) if is_specific => *current = Some((code, true)),
        _ => {}
    }
}

/// Extracts `region_tag` from leading multi-word tags, bracketed/delimited prefix tags,
/// leading word tags, or trailing bracketed tags. Leading pure-noise prefixes like `VIP |`
/// are skipped when scanning for a region tag.
fn extract_region_tag(cleaned: &str) -> (Option<String>, String) {
    let mut working = cleaned.trim();
    let mut region: Option<(String, bool)> = None;

    for _ in 0..3 {
        // Multi-word prefix (e.g. `United Kingdom | Movies`, `[United Kingdom] Cinema`)
        if let Some(caps) = multi_word_region_prefix_re().captures(working) {
            if let Some(rule) = lookup_tag("united kingdom") {
                update_region(&mut region, rule);
                let end = caps.get(0).map(|m| m.end()).unwrap_or(0);
                working = working[end..].trim();
                continue;
            }
        }

        // Delimited/bracketed prefix (e.g. `UK |`, `UK:`, `[UK]`, `(FR)`, `TN -`)
        if let Some(caps) = leading_delim_tag_re().captures(working) {
            let matched = caps
                .get(1)
                .or_else(|| caps.get(2))
                .or_else(|| caps.get(3))
                .map(|m| m.as_str());
            if let Some(tag_str) = matched {
                if let Some(rule) = lookup_tag(tag_str) {
                    update_region(&mut region, rule);
                    let end = caps.get(0).map(|m| m.end()).unwrap_or(0);
                    working = working[end..].trim();
                    continue;
                }
                if is_category_noise_token(tag_str) {
                    let end = caps.get(0).map(|m| m.end()).unwrap_or(0);
                    working = working[end..].trim();
                    continue;
                }
            }
        }

        break;
    }

    // Fallback: leading standalone word tag (e.g. `UK Movies`, `France Cinema`, `Arab Movies`)
    if region.is_none() {
        let mut scan = working;
        while let Some(caps) = leading_word_tag_re().captures(scan) {
            let Some(m) = caps.get(1) else {
                break;
            };
            let word = m.as_str();
            if is_category_noise_token(word) {
                scan = scan[m.end()..].trim();
                continue;
            }
            if let Some(rule) = lookup_tag(word) {
                // Only strip if matching the exact first word (not after stripping noise we'd lose
                // non-noise tokens; `scan` only skipped leading noise tokens).
                update_region(&mut region, rule);
                working = scan[m.end()..].trim();
            }
            break;
        }
    }

    // Fallback: trailing bracketed tag (e.g. `Movies [UK]`, `Sports (FR)`)
    let mut remainder = working.to_string();
    if region.is_none() {
        if let Some(caps) = trailing_multi_word_bracket_tag_re().captures(&remainder) {
            if let Some(rule) = lookup_tag("united kingdom") {
                update_region(&mut region, rule);
                let start = caps.get(0).map(|m| m.start()).unwrap_or(remainder.len());
                remainder.truncate(start);
            }
        } else if let Some(caps) = trailing_bracket_tag_re().captures(&remainder) {
            let matched = caps.get(1).or_else(|| caps.get(2)).map(|m| m.as_str());
            if let Some(rule) = matched.and_then(lookup_tag) {
                update_region(&mut region, rule);
                let start = caps.get(0).map(|m| m.start()).unwrap_or(remainder.len());
                remainder.truncate(start);
            }
        }
    }

    (region.map(|(code, _)| code), remainder.trim().to_string())
}

fn tokenize_category(text: &str) -> Vec<String> {
    // Protect `24/7` before replacing `/` with spaces.
    const SENTINEL: &str = " __twenty_four_seven__ ";
    let protected = twenty_four_seven_re().replace_all(text, SENTINEL);

    // Replace remaining structural delimiters with spaces so tokens split cleanly.
    let spaced: String = protected
        .chars()
        .map(|c| match c {
            '[' | ']' | '(' | ')' | '|' | ':' | '-' | '–' | '—' | '/' | '.' | '\'' => ' ',
            _ => c,
        })
        .collect();

    spaced
        .split_whitespace()
        .filter_map(|raw_tok| {
            if raw_tok == "__twenty_four_seven__" {
                return Some("24/7".to_string());
            }
            let trimmed = raw_tok.trim_matches(|c: char| !c.is_alphanumeric() && c != '+');
            if trimmed.is_empty() || trimmed == "+" {
                return None;
            }
            let check = trimmed.trim_end_matches('+');
            if !check.is_empty() && is_category_noise_token(check) {
                return None;
            }
            if is_category_noise_token(trimmed) {
                return None;
            }
            Some(trimmed.to_string())
        })
        .collect()
}

/// Maps unambiguous standalone genre words to canonical genre keys.
/// Returns `(canonical_genre, is_synonym)`.
fn map_standalone_genre(token: &str) -> Option<(&'static str, bool)> {
    match token {
        "movies" => Some(("movies", false)),
        "film" | "films" | "movie" | "cinema" | "cine" => Some(("movies", true)),

        "sports" => Some(("sports", false)),
        "sport" | "foot" | "football" | "soccer" => Some(("sports", true)),

        "kids" => Some(("kids", false)),
        "kid" | "children" | "junior" | "enfant" | "enfants" | "cartoon" | "cartoons" => {
            Some(("kids", true))
        }

        "news" => Some(("news", false)),
        "info" | "actualite" | "actualites" => Some(("news", true)),

        "documentaries" => Some(("documentaries", false)),
        "doc" | "docu" | "documentary" | "documentaire" => Some(("documentaries", true)),

        "music" => Some(("music", false)),
        "musique" => Some(("music", true)),

        "series" => Some(("series", false)),
        "serie" => Some(("series", true)),

        _ => None,
    }
}

fn title_case_token(token: &str) -> String {
    match token {
        "24/7" => "24/7".to_string(),
        "ppv" => "PPV".to_string(),
        "tv" => "TV".to_string(),
        "vod" => "VOD".to_string(),
        "f1" => "F1".to_string(),
        "nba" => "NBA".to_string(),
        "nfl" => "NFL".to_string(),
        "nhl" => "NHL".to_string(),
        "mlb" => "MLB".to_string(),
        "ufc" => "UFC".to_string(),
        "wwe" => "WWE".to_string(),
        "bbc" => "BBC".to_string(),
        "cnn" => "CNN".to_string(),
        "hbo" => "HBO".to_string(),
        "espn" => "ESPN".to_string(),
        "mbc" => "MBC".to_string(),
        "osn" => "OSN".to_string(),
        "amc" => "AMC".to_string(),
        "tnt" => "TNT".to_string(),
        "tf1" => "TF1".to_string(),
        "m6" => "M6".to_string(),
        _ => {
            let mut chars = token.chars();
            let Some(first) = chars.next() else {
                return String::new();
            };
            let mut out = String::with_capacity(token.len());
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
            out
        }
    }
}

fn build_display_name(region_tag: Option<&str>, tokens: &[String]) -> String {
    let body = tokens
        .iter()
        .map(|t| title_case_token(t))
        .collect::<Vec<_>>()
        .join(" ");

    match (region_tag, body.is_empty()) {
        (Some(region), false) => format!("{} • {}", region.to_uppercase(), body),
        (Some(region), true) => region.to_uppercase(),
        (None, false) => body,
        (None, true) => String::new(),
    }
}

/// Normalizes a provider category/group name for the Category Unifier:
/// 1. NFD-fold and strip combining diacritics (keeps base Arabic/Latin letters).
/// 2. Strip decorative clutter (emoji flags, stars, symbols, box-drawing chars) and collapse dotted codecs (`h.265` -> `h265`).
/// 3. Extract `region_tag` from prefix/bracket/word tags (or trailing brackets).
/// 4. Strip brackets, delimiters, and quality/codec junk while preserving `24/7` and brand names.
/// 5. Map unambiguous standalone genre words only when the cleaned category consists solely of that genre word.
/// 6. Build `normalized_key` and `display_name`.
pub fn normalize_category(raw_group: &str) -> NormalizedCategory {
    let folded = fold_nfd(raw_group);
    let cleaned = strip_decorative_clutter(&folded);
    let codec_collapsed = codec_dot_re().replace_all(&cleaned, "h26$1");

    let (region_tag, remainder) = extract_region_tag(&codec_collapsed);
    let mut tokens = tokenize_category(&remainder);

    let mut genre_key: Option<String> = None;
    let mut link_origin = LINK_ORIGIN_AUTO_EXACT.to_string();

    if tokens.len() == 1 {
        if let Some((canonical, is_synonym)) = map_standalone_genre(&tokens[0]) {
            genre_key = Some(canonical.to_string());
            tokens[0] = canonical.to_string();
            if is_synonym {
                link_origin = LINK_ORIGIN_AUTO_SYNONYM.to_string();
            }
        }
    }

    let joined_tokens = tokens.join(" ");
    let normalized_key = match (&region_tag, joined_tokens.is_empty()) {
        (Some(region), false) => format!("{region}:{joined_tokens}"),
        (Some(region), true) => region.clone(),
        (None, false) => joined_tokens.clone(),
        (None, true) => String::new(),
    };

    let display_name = build_display_name(region_tag.as_deref(), &tokens);

    NormalizedCategory {
        normalized_key,
        display_name,
        region_tag,
        genre_key,
        link_origin,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unifies_uk_movie_variants() {
        let a = normalize_category("UK | MOVIES 4K");
        let b = normalize_category("UK: ★ Films HD ★");
        let c = normalize_category("[UK] Cinema");

        assert_eq!(a.normalized_key, "uk:movies");
        assert_eq!(b.normalized_key, "uk:movies");
        assert_eq!(c.normalized_key, "uk:movies");

        assert_eq!(a.display_name, "UK • Movies");
        assert_eq!(b.display_name, "UK • Movies");
        assert_eq!(c.display_name, "UK • Movies");

        assert_eq!(a.region_tag.as_deref(), Some("uk"));
        assert_eq!(b.region_tag.as_deref(), Some("uk"));
        assert_eq!(c.region_tag.as_deref(), Some("uk"));

        assert_eq!(a.genre_key.as_deref(), Some("movies"));
        assert_eq!(b.genre_key.as_deref(), Some("movies"));
        assert_eq!(c.genre_key.as_deref(), Some("movies"));

        assert_eq!(a.link_origin, LINK_ORIGIN_AUTO_EXACT);
        assert_eq!(b.link_origin, LINK_ORIGIN_AUTO_SYNONYM);
        assert_eq!(c.link_origin, LINK_ORIGIN_AUTO_SYNONYM);
    }

    #[test]
    fn preserves_specialty_and_brand_groups() {
        let twenty_four_seven = normalize_category("24/7");
        assert_eq!(twenty_four_seven.normalized_key, "24/7");
        assert_eq!(twenty_four_seven.display_name, "24/7");
        assert_eq!(twenty_four_seven.genre_key, None);
        assert_eq!(twenty_four_seven.link_origin, LINK_ORIGIN_AUTO_EXACT);

        let ppv = normalize_category("PPV / Events");
        assert_eq!(ppv.normalized_key, "ppv events");
        assert_eq!(ppv.display_name, "PPV Events");
        assert_eq!(ppv.genre_key, None);
        assert_eq!(ppv.link_origin, LINK_ORIGIN_AUTO_EXACT);

        let sky = normalize_category("Sky Cinema");
        assert_eq!(sky.normalized_key, "sky cinema");
        assert_eq!(sky.display_name, "Sky Cinema");
        assert_eq!(sky.genre_key, None);
        assert_eq!(sky.link_origin, LINK_ORIGIN_AUTO_EXACT);

        let uk_sky = normalize_category("UK | Sky Cinema 4K");
        assert_eq!(uk_sky.normalized_key, "uk:sky cinema");
        assert_eq!(uk_sky.display_name, "UK • Sky Cinema");
        assert_eq!(uk_sky.region_tag.as_deref(), Some("uk"));
        assert_eq!(uk_sky.genre_key, None);

        let tf_movies = normalize_category("24/7 Movies");
        assert_eq!(tf_movies.normalized_key, "24/7 movies");
        assert_eq!(tf_movies.genre_key, None);
    }

    #[test]
    fn folds_french_and_arabic_diacritics_without_losing_base_letters() {
        let fr_news = normalize_category("FR | Actualités HD");
        assert_eq!(fr_news.normalized_key, "fr:news");
        assert_eq!(fr_news.display_name, "FR • News");
        assert_eq!(fr_news.genre_key.as_deref(), Some("news"));
        assert_eq!(fr_news.link_origin, LINK_ORIGIN_AUTO_SYNONYM);

        let fr_cine = normalize_category("France • Cinéma");
        assert_eq!(fr_cine.normalized_key, "fr:movies");
        assert_eq!(fr_cine.display_name, "FR • Movies");
        assert_eq!(fr_cine.link_origin, LINK_ORIGIN_AUTO_SYNONYM);

        let fr_telefoot = normalize_category("FR | Téléfoot");
        assert_eq!(fr_telefoot.normalized_key, "fr:telefoot");
        assert_eq!(fr_telefoot.display_name, "FR • Telefoot");
        assert_eq!(fr_telefoot.genre_key, None);

        let ar_movies = normalize_category("AR | أَفْلَام 4K");
        assert_eq!(ar_movies.region_tag.as_deref(), Some("ar"));
        assert_eq!(ar_movies.normalized_key, "ar:افلام");
        assert_eq!(ar_movies.display_name, "AR • افلام");
        assert_eq!(ar_movies.genre_key, None);

        let ar_sports = normalize_category("Arab • رِيَاضَة");
        assert_eq!(ar_sports.region_tag.as_deref(), Some("ar"));
        assert_eq!(ar_sports.normalized_key, "ar:رياضة");
        assert_eq!(ar_sports.display_name, "AR • رياضة");
    }

    #[test]
    fn keeps_regions_distinct_for_same_genre() {
        let fr = normalize_category("FR: Sport FHD");
        let tn = normalize_category("TN | Sports HEVC");

        assert_eq!(fr.region_tag.as_deref(), Some("fr"));
        assert_eq!(tn.region_tag.as_deref(), Some("tn"));
        assert_eq!(fr.genre_key.as_deref(), Some("sports"));
        assert_eq!(tn.genre_key.as_deref(), Some("sports"));
        assert_ne!(fr.normalized_key, tn.normalized_key);
        assert_eq!(fr.normalized_key, "fr:sports");
        assert_eq!(tn.normalized_key, "tn:sports");
        assert_eq!(fr.display_name, "FR • Sports");
        assert_eq!(tn.display_name, "TN • Sports");
        assert_eq!(fr.link_origin, LINK_ORIGIN_AUTO_SYNONYM);
        assert_eq!(tn.link_origin, LINK_ORIGIN_AUTO_EXACT);
    }

    #[test]
    fn strips_emoji_flags_box_drawing_and_codec_junk() {
        let flagged = normalize_category("🇬🇧 ╔═ UK ═╗ Movies 2160P H.265 60FPS VIP RAW LQ HQ");
        assert_eq!(flagged.normalized_key, "uk:movies");
        assert_eq!(flagged.display_name, "UK • Movies");
        assert_eq!(flagged.region_tag.as_deref(), Some("uk"));
        assert_eq!(flagged.genre_key.as_deref(), Some("movies"));

        let multi = normalize_category("United Kingdom » Films 1080i 50fps");
        assert_eq!(multi.normalized_key, "uk:movies");
        assert_eq!(multi.display_name, "UK • Movies");
        assert_eq!(multi.link_origin, LINK_ORIGIN_AUTO_SYNONYM);

        let gb = normalize_category("GB - Film 720p H264 SD");
        assert_eq!(gb.normalized_key, "uk:movies");
        assert_eq!(gb.display_name, "UK • Movies");
    }

    #[test]
    fn maps_all_standalone_genre_synonyms() {
        assert_eq!(normalize_category("FR | Enfants").normalized_key, "fr:kids");
        assert_eq!(normalize_category("US | Cartoons").normalized_key, "us:kids");
        assert_eq!(normalize_category("FR | Documentaire").normalized_key, "fr:documentaries");
        assert_eq!(normalize_category("UK | Doc").normalized_key, "uk:documentaries");
        assert_eq!(normalize_category("FR | Musique").normalized_key, "fr:music");
        assert_eq!(normalize_category("FR | Série").normalized_key, "fr:series");
        assert_eq!(normalize_category("TN | Foot").normalized_key, "tn:sports");
        assert_eq!(normalize_category("US | Soccer").normalized_key, "us:sports");
        assert_eq!(normalize_category("FR | Info").normalized_key, "fr:news");
        assert_eq!(normalize_category("EG | Cinema").normalized_key, "eg:movies");
        assert_eq!(normalize_category("DZ | Films").normalized_key, "dz:movies");
        assert_eq!(normalize_category("MA | Movies").normalized_key, "ma:movies");
    }
}
