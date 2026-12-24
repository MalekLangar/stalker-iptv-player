use crate::catalog_db::{
    compute_is_fake_4k, format_probed_resolution_label, load_canonical_feeds_map_sync,
};
use crate::models::ChannelFeedDto;
use chrono::Utc;
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleCombinator {
    All,
    Any,
}

impl Default for RuleCombinator {
    fn default() -> Self {
        Self::All
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleField {
    Height,
    Status,
    AdvertisedRes,
    HasCatchup,
    LinkedCount,
    GroupContains,
    RawNameContains,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOperator {
    Eq,
    Neq,
    Gt,
    Gte,
    Lt,
    Lte,
    Contains,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RuleValue {
    Bool(bool),
    Int(i64),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SmartCollectionRule {
    pub field: RuleField,
    pub op: RuleOperator,
    pub value: RuleValue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SmartCollectionRuleset {
    #[serde(default)]
    pub combinator: RuleCombinator,
    #[serde(default)]
    pub rules: Vec<SmartCollectionRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmartCollection {
    pub id: String,
    pub name: String,
    pub rules_json: String,
    pub is_builtin: bool,
    pub sort_order: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmartCollectionChannel {
    pub provider_channel_id: String,
    pub provider_id: String,
    pub remote_id: String,
    pub canonical_channel_id: String,
    pub raw_name: String,
    pub group_name: String,
    pub logo_url: Option<String>,
    pub cmd: String,
    pub advertised_res: Option<i64>,
    pub has_catchup: bool,
    pub archive_duration_hours: Option<i64>,
    pub linked_count: i64,
    pub status: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub fps: Option<f64>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub bitrate_bps: Option<i64>,
    pub source: String,
    pub is_fake_4k: bool,
    #[serde(default)]
    pub display_number: String,
    #[serde(default)]
    pub epg_id: Option<String>,
    #[serde(default)]
    pub feed_count: usize,
    #[serde(default)]
    pub feeds: Vec<ChannelFeedDto>,
    #[serde(default)]
    pub best_resolution_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompiledWhereClause {
    pub sql: String,
    pub params: Vec<Value>,
}

pub fn parse_ruleset(rules_json: &str) -> Result<SmartCollectionRuleset, String> {
    serde_json::from_str::<SmartCollectionRuleset>(rules_json)
        .map_err(|e| format!("Invalid smart collection rules_json: {e}"))
}

fn value_as_i64(val: &RuleValue, field_name: &str) -> Result<i64, String> {
    match val {
        RuleValue::Int(n) => Ok(*n),
        RuleValue::Bool(b) => Ok(if *b { 1 } else { 0 }),
        RuleValue::Text(s) => s
            .trim()
            .parse::<i64>()
            .map_err(|_| format!("Expected integer value for field '{field_name}'")),
    }
}

fn value_as_text(val: &RuleValue, _field_name: &str) -> Result<String, String> {
    match val {
        RuleValue::Text(s) => Ok(s.clone()),
        RuleValue::Int(n) => Ok(n.to_string()),
        RuleValue::Bool(b) => Ok(if *b { "true".to_string() } else { "false".to_string() }),
    }
}

fn compile_numeric_op(op: RuleOperator, field_name: &str) -> Result<&'static str, String> {
    match op {
        RuleOperator::Eq => Ok("="),
        RuleOperator::Neq => Ok("!="),
        RuleOperator::Gt => Ok(">"),
        RuleOperator::Gte => Ok(">="),
        RuleOperator::Lt => Ok("<"),
        RuleOperator::Lte => Ok("<="),
        RuleOperator::Contains => Err(format!(
            "Operator 'contains' is not valid for numeric field '{field_name}'"
        )),
    }
}

fn compile_text_eq_op(op: RuleOperator, field_name: &str) -> Result<&'static str, String> {
    match op {
        RuleOperator::Eq => Ok("="),
        RuleOperator::Neq => Ok("!="),
        _ => Err(format!(
            "Only 'eq'/'neq' operators are valid for field '{field_name}'"
        )),
    }
}

fn escape_like_pattern(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('%');
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('%');
    out
}

/// Compiles `rules_json` using strictly allow-listed fields/operators into fixed SQL fragments
/// and bound `?` parameters. Zero user input is ever interpolated into SQL.
pub fn compile_rules_to_sql(rules_json: &str) -> Result<CompiledWhereClause, String> {
    let ruleset = parse_ruleset(rules_json)?;
    if ruleset.rules.is_empty() {
        return Ok(CompiledWhereClause {
            sql: "1 = 1".to_string(),
            params: Vec::new(),
        });
    }

    let mut fragments: Vec<String> = Vec::with_capacity(ruleset.rules.len());
    let mut params: Vec<Value> = Vec::with_capacity(ruleset.rules.len());

    for rule in &ruleset.rules {
        match rule.field {
            RuleField::Height => {
                let op_sql = compile_numeric_op(rule.op, "height")?;
                let num = value_as_i64(&rule.value, "height")?;
                fragments.push(format!("COALESCE(pt.height, 0) {op_sql} ?"));
                params.push(Value::Integer(num));
            }
            RuleField::AdvertisedRes => {
                let op_sql = compile_numeric_op(rule.op, "advertised_res")?;
                let num = value_as_i64(&rule.value, "advertised_res")?;
                fragments.push(format!("COALESCE(pc.advertised_res, 0) {op_sql} ?"));
                params.push(Value::Integer(num));
            }
            RuleField::LinkedCount => {
                let op_sql = compile_numeric_op(rule.op, "linked_count")?;
                let num = value_as_i64(&rule.value, "linked_count")?;
                fragments.push(format!("COALESCE(lc.linked_count, 0) {op_sql} ?"));
                params.push(Value::Integer(num));
            }
            RuleField::HasCatchup => {
                let op_sql = match rule.op {
                    RuleOperator::Eq => "=",
                    RuleOperator::Neq => "!=",
                    _ => return Err("Only 'eq'/'neq' operators are valid for 'has_catchup'".to_string()),
                };
                let flag = match &rule.value {
                    RuleValue::Bool(b) => {
                        if *b { 1 } else { 0 }
                    }
                    RuleValue::Int(n) => {
                        if *n != 0 { 1 } else { 0 }
                    }
                    RuleValue::Text(s) => match s.trim().to_ascii_lowercase().as_str() {
                        "true" | "1" | "yes" => 1,
                        "false" | "0" | "no" => 0,
                        _ => return Err("Expected boolean value for 'has_catchup'".to_string()),
                    },
                };
                fragments.push(format!("pc.has_catchup {op_sql} ?"));
                params.push(Value::Integer(flag));
            }
            RuleField::Status => {
                let op_sql = compile_text_eq_op(rule.op, "status")?;
                let text = value_as_text(&rule.value, "status")?
                    .trim()
                    .to_ascii_lowercase();
                if text.is_empty() {
                    return Err("Field 'status' value cannot be empty".to_string());
                }
                fragments.push(format!("COALESCE(pt.status, 'unknown') {op_sql} ?"));
                params.push(Value::Text(text));
            }
            RuleField::GroupContains => {
                match rule.op {
                    RuleOperator::Contains => {
                        let text = value_as_text(&rule.value, "group_contains")?;
                        fragments.push(
                            "LOWER(pc.group_name) LIKE LOWER(?) ESCAPE '\\'".to_string(),
                        );
                        params.push(Value::Text(escape_like_pattern(&text)));
                    }
                    _ => {
                        return Err(
                            "Only 'contains' operator is valid for 'group_contains'".to_string(),
                        )
                    }
                }
            }
            RuleField::RawNameContains => {
                match rule.op {
                    RuleOperator::Contains => {
                        let text = value_as_text(&rule.value, "raw_name_contains")?;
                        fragments.push(
                            "LOWER(pc.raw_name) LIKE LOWER(?) ESCAPE '\\'".to_string(),
                        );
                        params.push(Value::Text(escape_like_pattern(&text)));
                    }
                    _ => {
                        return Err(
                            "Only 'contains' operator is valid for 'raw_name_contains'".to_string(),
                        )
                    }
                }
            }
        }
    }

    let joiner = match ruleset.combinator {
        RuleCombinator::All => " AND ",
        RuleCombinator::Any => " OR ",
    };
    let sql = if fragments.len() == 1 {
        fragments.remove(0)
    } else {
        format!("({})", fragments.join(joiner))
    };

    Ok(CompiledWhereClause { sql, params })
}

struct BuiltinDef {
    id: &'static str,
    name: &'static str,
    rules_json: &'static str,
    sort_order: i64,
}

const BUILTIN_COLLECTIONS: &[BuiltinDef] = &[
    BuiltinDef {
        id: "builtin-verified-fhd-sports",
        name: "Verified FHD+ Sports",
        rules_json: r#"{"combinator":"all","rules":[{"field":"status","op":"eq","value":"alive"},{"field":"height","op":"gte","value":1080},{"field":"group_contains","op":"contains","value":"sport"}]}"#,
        sort_order: 1,
    },
    BuiltinDef {
        id: "builtin-failover-protected",
        name: "Failover-Protected",
        rules_json: r#"{"combinator":"all","rules":[{"field":"linked_count","op":"gte","value":2}]}"#,
        sort_order: 2,
    },
    BuiltinDef {
        id: "builtin-fake-4k-detector",
        name: "Fake 4K Detector",
        rules_json: r#"{"combinator":"all","rules":[{"field":"advertised_res","op":"gte","value":2160},{"field":"status","op":"eq","value":"alive"},{"field":"height","op":"lt","value":1080}]}"#,
        sort_order: 3,
    },
    BuiltinDef {
        id: "builtin-alive-only",
        name: "Alive Only",
        rules_json: r#"{"combinator":"all","rules":[{"field":"status","op":"eq","value":"alive"}]}"#,
        sort_order: 4,
    },
];

pub fn seed_builtin_collections(conn: &Connection) -> Result<(), String> {
    let now = Utc::now().timestamp();
    for def in BUILTIN_COLLECTIONS {
        // Validate built-in rules at seed time.
        let _ = compile_rules_to_sql(def.rules_json)?;
        conn.execute(
            "INSERT OR IGNORE INTO smart_collections
                (id, name, rules_json, is_builtin, sort_order, created_at, updated_at)
             VALUES (?1, ?2, ?3, 1, ?4, ?5, ?5)",
            params![def.id, def.name, def.rules_json, def.sort_order, now],
        )
        .map_err(|e| format!("Failed to seed smart collection '{}': {e}", def.id))?;
    }
    Ok(())
}

pub fn list_smart_collections_sync(conn: &Connection) -> Result<Vec<SmartCollection>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, rules_json, is_builtin, sort_order, created_at, updated_at
             FROM smart_collections
             ORDER BY is_builtin DESC, sort_order ASC, name ASC",
        )
        .map_err(|e| format!("Failed to prepare smart collections query: {e}"))?;

    let rows = stmt
        .query_map([], |row| {
            let builtin_int: i64 = row.get(3)?;
            Ok(SmartCollection {
                id: row.get(0)?,
                name: row.get(1)?,
                rules_json: row.get(2)?,
                is_builtin: builtin_int != 0,
                sort_order: row.get(4)?,
                created_at: row.get(5)?,
                updated_at: row.get(6)?,
            })
        })
        .map_err(|e| format!("Failed to list smart collections: {e}"))?;

    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(|e| format!("Failed to read smart collection row: {e}"))?);
    }
    Ok(out)
}

pub fn save_smart_collection_sync(
    conn: &Connection,
    id: Option<&str>,
    name: &str,
    rules_json: &str,
    sort_order: Option<i64>,
) -> Result<SmartCollection, String> {
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err("Smart collection name cannot be empty".to_string());
    }
    // Strictly validate and compile rules before persisting.
    let _ = compile_rules_to_sql(rules_json)?;

    let now = Utc::now().timestamp();
    let target_id = id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("sc-{}", Uuid::new_v4()));

    let existing: Option<(i64, i64, i64)> = conn
        .query_row(
            "SELECT is_builtin, sort_order, created_at FROM smart_collections WHERE id = ?1",
            params![target_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| format!("Failed to inspect smart collection: {e}"))?;

    if let Some((is_builtin, prev_sort, created_at)) = existing {
        if is_builtin != 0 {
            return Err("Built-in smart collections cannot be modified".to_string());
        }
        let next_sort = sort_order.unwrap_or(prev_sort);
        conn.execute(
            "UPDATE smart_collections
             SET name = ?1, rules_json = ?2, sort_order = ?3, updated_at = ?4
             WHERE id = ?5",
            params![clean_name, rules_json, next_sort, now, target_id],
        )
        .map_err(|e| format!("Failed to update smart collection: {e}"))?;
        Ok(SmartCollection {
            id: target_id,
            name: clean_name.to_string(),
            rules_json: rules_json.to_string(),
            is_builtin: false,
            sort_order: next_sort,
            created_at,
            updated_at: now,
        })
    } else {
        let next_sort = sort_order.unwrap_or(100);
        conn.execute(
            "INSERT INTO smart_collections
                (id, name, rules_json, is_builtin, sort_order, created_at, updated_at)
             VALUES (?1, ?2, ?3, 0, ?4, ?5, ?5)",
            params![target_id, clean_name, rules_json, next_sort, now],
        )
        .map_err(|e| format!("Failed to insert smart collection: {e}"))?;
        Ok(SmartCollection {
            id: target_id,
            name: clean_name.to_string(),
            rules_json: rules_json.to_string(),
            is_builtin: false,
            sort_order: next_sort,
            created_at: now,
            updated_at: now,
        })
    }
}

pub fn delete_smart_collection_sync(conn: &Connection, id: &str) -> Result<bool, String> {
    let is_builtin: Option<i64> = conn
        .query_row(
            "SELECT is_builtin FROM smart_collections WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("Failed to check smart collection: {e}"))?;

    match is_builtin {
        None => Ok(false),
        Some(1) => Err("Built-in smart collections cannot be deleted".to_string()),
        Some(_) => {
            let changed = conn
                .execute("DELETE FROM smart_collections WHERE id = ?1", params![id])
                .map_err(|e| format!("Failed to delete smart collection: {e}"))?;
            Ok(changed > 0)
        }
    }
}

pub fn evaluate_smart_collection_sync(
    conn: &Connection,
    collection_id: &str,
    provider_id_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<SmartCollectionChannel>, String> {
    let rules_json: String = conn
        .query_row(
            "SELECT rules_json FROM smart_collections WHERE id = ?1",
            params![collection_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("Failed to load smart collection '{collection_id}': {e}"))?
        .ok_or_else(|| format!("Smart collection '{collection_id}' not found"))?;

    evaluate_rules_sync(conn, &rules_json, provider_id_filter, limit)
}

pub fn evaluate_rules_sync(
    conn: &Connection,
    rules_json: &str,
    provider_id_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<SmartCollectionChannel>, String> {
    let compiled = compile_rules_to_sql(rules_json)?;
    let clamped_limit = limit.clamp(1, 1000) as i64;

    let mut bind_params = compiled.params;
    let provider_clause = if let Some(pid) = provider_id_filter.filter(|s| !s.trim().is_empty()) {
        bind_params.push(Value::Text(pid.to_string()));
        " AND pc.provider_id = ?"
    } else {
        ""
    };
    bind_params.push(Value::Integer(clamped_limit));

    let sql = format!(
        "SELECT
            pc.id,
            pc.provider_id,
            pc.remote_id,
            pc.canonical_channel_id,
            pc.raw_name,
            pc.group_name,
            pc.logo_url,
            pc.cmd,
            pc.advertised_res,
            pc.has_catchup,
            pc.archive_duration_hours,
            COALESCE(lc.linked_count, 0) AS linked_count,
            COALESCE(pt.status, 'unknown') AS status,
            pt.width,
            pt.height,
            pt.fps,
            pt.video_codec,
            pt.audio_codec,
            pt.bitrate_bps,
            COALESCE(pt.source, 'unknown') AS source
         FROM provider_channels pc
         LEFT JOIN probe_telemetry pt ON pt.provider_channel_id = pc.id
         LEFT JOIN (
            SELECT canonical_channel_id, COUNT(*) AS linked_count
            FROM provider_channels
            WHERE is_active = 1
            GROUP BY canonical_channel_id
         ) lc ON lc.canonical_channel_id = pc.canonical_channel_id
         WHERE pc.is_active = 1 AND ({where_sql}){provider_clause}
         ORDER BY COALESCE(pt.height, 0) DESC, pc.raw_name ASC
         LIMIT ?",
        where_sql = compiled.sql,
        provider_clause = provider_clause,
    );

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("Failed to prepare smart collection evaluation SQL: {e}"))?;

    let rows = stmt
        .query_map(params_from_iter(bind_params), |row| {
            let has_catchup_int: i64 = row.get(9)?;
            let advertised_res: Option<i64> = row.get(8)?;
            let status: String = row.get(12)?;
            let height: Option<i64> = row.get(14)?;
            Ok(SmartCollectionChannel {
                provider_channel_id: row.get(0)?,
                provider_id: row.get(1)?,
                remote_id: row.get(2)?,
                canonical_channel_id: row.get(3)?,
                raw_name: row.get(4)?,
                group_name: row.get(5)?,
                logo_url: row.get(6)?,
                cmd: row.get(7)?,
                advertised_res,
                has_catchup: has_catchup_int != 0,
                archive_duration_hours: row.get(10)?,
                linked_count: row.get(11)?,
                is_fake_4k: compute_is_fake_4k(advertised_res, &status, height),
                status,
                width: row.get(13)?,
                height,
                fps: row.get(15)?,
                video_codec: row.get(16)?,
                audio_codec: row.get(17)?,
                bitrate_bps: row.get(18)?,
                source: row.get(19)?,
                display_number: String::new(),
                epg_id: None,
                feed_count: 1,
                feeds: Vec::new(),
                best_resolution_label: None,
            })
        })
        .map_err(|e| format!("Failed to execute smart collection query: {e}"))?;

    // Collapse results to ONE row per canonical_channel_id with ordered feeds and aggregated metadata.
    let mut raw_rows = Vec::new();
    let mut seen_canon: HashSet<String> = HashSet::new();
    let mut canon_ids: Vec<String> = Vec::new();
    for item in rows {
        let r = item.map_err(|e| format!("Failed to read evaluated channel row: {e}"))?;
        if seen_canon.insert(r.canonical_channel_id.clone()) {
            canon_ids.push(r.canonical_channel_id.clone());
            raw_rows.push(r);
        }
    }

    let now_ts = Utc::now().timestamp();
    let feeds_map = load_canonical_feeds_map_sync(conn, &canon_ids, now_ts)?;

    let mut out = Vec::with_capacity(raw_rows.len());
    for mut row in raw_rows {
        if let Some((canon_name, canon_logo, feeds)) = feeds_map.get(&row.canonical_channel_id) {
            if let Some(primary) = feeds.first() {
                let agg_catchup = feeds.iter().any(|f| f.has_catchup);
                let agg_archive_hours = feeds.iter().filter_map(|f| f.archive_duration_hours).max();
                let preferred_logo = feeds
                    .iter()
                    .find_map(|f| f.logo_url.as_deref().map(str::trim).filter(|s| !s.is_empty()))
                    .or_else(|| canon_logo.as_deref().map(str::trim).filter(|s| !s.is_empty()))
                    .map(ToOwned::to_owned);
                let preferred_epg = feeds
                    .iter()
                    .find_map(|f| f.epg_id.as_deref().map(str::trim).filter(|s| !s.is_empty()))
                    .map(ToOwned::to_owned);
                let best_alive = feeds
                    .iter()
                    .filter(|f| f.status.eq_ignore_ascii_case("alive") && f.probed_height.unwrap_or(0) > 0)
                    .max_by_key(|f| f.probed_height.unwrap_or(0));

                row.provider_channel_id = primary.provider_channel_id.clone();
                row.provider_id = primary.provider_id.clone();
                row.remote_id = primary.remote_id.clone();
                row.display_number = primary.display_number.clone();
                if feeds.len() > 1 {
                    if let Some(clean) = feeds
                        .iter()
                        .filter(|f| f.advertised_res.is_none() && !f.is_backup_tag && !f.raw_name.trim().is_empty())
                        .min_by_key(|f| f.raw_name.len())
                    {
                        row.raw_name = clean.raw_name.trim().to_string();
                    } else if !canon_name.trim().is_empty() {
                        row.raw_name = canon_name.trim().to_string();
                    }
                }
                row.cmd = primary.cmd.clone();
                row.logo_url = preferred_logo;
                row.epg_id = preferred_epg;
                row.has_catchup = agg_catchup;
                row.archive_duration_hours = agg_archive_hours;
                row.linked_count = feeds.len() as i64;
                row.feed_count = feeds.len();
                if let Some(best) = best_alive {
                    row.best_resolution_label = format_probed_resolution_label(
                        &best.status,
                        best.probed_height,
                        best.fps,
                        best.is_fake_4k,
                    );
                    if row.height.unwrap_or(0) < best.probed_height.unwrap_or(0) {
                        row.width = best.probed_width;
                        row.height = best.probed_height;
                        row.fps = best.fps;
                        row.status = best.status.clone();
                        row.is_fake_4k = best.is_fake_4k;
                    }
                }
                row.feeds = feeds.clone();
            }
        }
        out.push(row);
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_db::{
        record_mpv_passive_telemetry_sync, upsert_live_channels_sync, upsert_provider_sync,
        CatalogDb, PassiveProbeSnapshot,
    };
    use crate::models::ChannelItem;

    fn make_ch(id: &str, name: &str, has_archive: bool) -> ChannelItem {
        ChannelItem {
            id: id.to_string(),
            number: id.to_string(),
            name: name.to_string(),
            logo: None,
            category_id: "1".to_string(),
            cmd: format!("ffmpeg http://example.com/{id}.ts"),
            has_archive,
            archive_duration_hours: if has_archive { Some(48) } else { None },
            canonical_id: None,
            epg_id: None,
            feed_count: 1,
            feeds: Vec::new(),
            best_resolution_label: None,
            best_is_fake_4k: false,
        }
    }

    #[test]
    fn compiles_allow_listed_rules_with_bound_params_and_no_injection() {
        let injection = r#"{"combinator":"all","rules":[{"field":"raw_name_contains","op":"contains","value":"' OR 1=1; --"}]}"#;
        let compiled = compile_rules_to_sql(injection).expect("compile injection input");
        assert_eq!(compiled.sql, "LOWER(pc.raw_name) LIKE LOWER(?) ESCAPE '\\'");
        assert!(!compiled.sql.contains("OR 1=1"));
        assert!(!compiled.sql.contains("--"));
        assert_eq!(
            compiled.params,
            vec![Value::Text("%' OR 1=1; --%".to_string())]
        );

        let unknown_field =
            r#"{"combinator":"all","rules":[{"field":"password","op":"eq","value":"abc"}]}"#;
        assert!(compile_rules_to_sql(unknown_field).is_err());

        let bad_op =
            r#"{"combinator":"all","rules":[{"field":"height","op":"contains","value":"1080"}]}"#;
        assert!(compile_rules_to_sql(bad_op).is_err());
    }

    #[test]
    fn seeds_builtins_and_evaluates_fake_4k_and_sports_rules() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let conn_arc = db.path();
        let _ = conn_arc;

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            db.with_conn(|conn| {
                let list = list_smart_collections_sync(conn)?;
                assert_eq!(list.len(), 4);
                assert!(list.iter().any(|c| c.name == "Verified FHD+ Sports"));
                assert!(list.iter().any(|c| c.name == "Failover-Protected"));
                assert!(list.iter().any(|c| c.name == "Fake 4K Detector"));
                assert!(list.iter().any(|c| c.name == "Alive Only"));

                upsert_provider_sync(conn, "p1", "Provider 1", "stalker", "acct-1")?;
                upsert_live_channels_sync(
                    conn,
                    "p1",
                    &[
                        (make_ch("1", "Sky Sports 4K", true), "UK Sports".to_string()),
                        (make_ch("2", "beIN Sports FHD", false), "Sports".to_string()),
                        (make_ch("3", "True UHD 4K", false), "Movies".to_string()),
                        (make_ch("4", "Unprobed HD", false), "News".to_string()),
                    ],
                )?;

                // Channel 1: advertised 4K (2160) but actually 720p -> Fake 4K!
                record_mpv_passive_telemetry_sync(
                    conn,
                    &PassiveProbeSnapshot {
                        provider_id: "p1".to_string(),
                        remote_id: "1".to_string(),
                        width: 1280,
                        height: Some(720),
                        fps: Some(50.0),
                        video_codec: Some("h264".to_string()),
                        audio_codec: Some("aac".to_string()),
                        bitrate_bps: None,
                    },
                )?;
                // Channel 2: 1080p50 Sports -> Verified FHD+ Sports
                record_mpv_passive_telemetry_sync(
                    conn,
                    &PassiveProbeSnapshot {
                        provider_id: "p1".to_string(),
                        remote_id: "2".to_string(),
                        width: 1920,
                        height: Some(1080),
                        fps: Some(50.0),
                        video_codec: Some("hevc".to_string()),
                        audio_codec: Some("ac3".to_string()),
                        bitrate_bps: Some(8_000_000),
                    },
                )?;
                // Channel 3: genuine 2160p -> Alive, NOT Fake 4K
                record_mpv_passive_telemetry_sync(
                    conn,
                    &PassiveProbeSnapshot {
                        provider_id: "p1".to_string(),
                        remote_id: "3".to_string(),
                        width: 3840,
                        height: Some(2160),
                        fps: Some(60.0),
                        video_codec: Some("hevc".to_string()),
                        audio_codec: Some("eac3".to_string()),
                        bitrate_bps: Some(15_000_000),
                    },
                )?;

                let fake_4k =
                    evaluate_smart_collection_sync(conn, "builtin-fake-4k-detector", None, 50)?;
                assert_eq!(fake_4k.len(), 1);
                assert_eq!(fake_4k[0].remote_id, "1");
                assert!(fake_4k[0].is_fake_4k);

                let sports_fhd =
                    evaluate_smart_collection_sync(conn, "builtin-verified-fhd-sports", None, 50)?;
                assert_eq!(sports_fhd.len(), 1);
                assert_eq!(sports_fhd[0].remote_id, "2");

                let alive = evaluate_smart_collection_sync(conn, "builtin-alive-only", None, 50)?;
                assert_eq!(alive.len(), 3);

                // Custom SQL-injection attempt via raw_name_contains returns 0 rows safely.
                let custom = save_smart_collection_sync(
                    conn,
                    None,
                    "Injection Test",
                    r#"{"combinator":"all","rules":[{"field":"raw_name_contains","op":"contains","value":"' OR '1'='1"}]}"#,
                    None,
                )?;
                let injected_rows = evaluate_smart_collection_sync(conn, &custom.id, None, 50)?;
                assert!(injected_rows.is_empty());

                // Also verify built-in cannot be deleted.
                assert!(delete_smart_collection_sync(conn, "builtin-alive-only").is_err());
                assert!(delete_smart_collection_sync(conn, &custom.id)?);
                Ok(())
            })
            .await
            .unwrap();
        });
    }

    #[test]
    fn evaluates_failover_protected_with_two_linked_sources() {
        let db = CatalogDb::open_in_memory().expect("open in-memory db");
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            db.with_conn(|conn| {
                upsert_provider_sync(conn, "p1", "P1", "stalker", "a1")?;
                upsert_provider_sync(conn, "p2", "P2", "xtream", "a2")?;
                conn.execute(
                    "INSERT INTO canonical_channels (id, display_name, normalized_name, pinned_source_id, created_at, updated_at)
                     VALUES ('c-shared', 'ESPN', 'espn', NULL, 1, 1)",
                    [],
                )
                .map_err(|e| e.to_string())?;
                conn.execute(
                    "INSERT INTO provider_channels (id, provider_id, remote_id, canonical_channel_id, raw_name, created_at, updated_at)
                     VALUES ('p1::1', 'p1', '1', 'c-shared', 'ESPN HD', 1, 1),
                            ('p2::9', 'p2', '9', 'c-shared', 'ESPN FHD', 1, 1)",
                    [],
                )
                .map_err(|e| e.to_string())?;

                let protected =
                    evaluate_smart_collection_sync(conn, "builtin-failover-protected", None, 50)?;
                assert_eq!(protected.len(), 1, "linked sources must collapse to 1 canonical row");
                assert_eq!(protected[0].linked_count, 2);
                assert_eq!(protected[0].feed_count, 2);
                assert_eq!(protected[0].feeds.len(), 2);
                Ok(())
            })
            .await
            .unwrap();
        });
    }
}
