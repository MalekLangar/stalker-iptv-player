use rusqlite::{params, Connection};
use serde::Serialize;
use stalker_pulse_lib::catalog_db::{
    assign_channel_category_sync, get_channel_audio_prefs_sync,
    get_channels_for_canonical_category_with_mode_sync, get_unified_categories_sync,
    search_live_channels_sync, sqlite_compile_options, sync_provider_categories_sync,
    unmerge_all_categories_sync, upsert_live_channels_with_options_sync, upsert_provider_sync,
    CatalogDb, LiveCategoryFilter,
};
use stalker_pulse_lib::category_normalizer::normalize_category;
use stalker_pulse_lib::channel_matcher::{
    run_channel_matching, unmerge_all_channels_sync, MatcherConfig,
};
use stalker_pulse_lib::channel_normalizer::normalize_channel;
use stalker_pulse_lib::custom_epg::{
    get_epg_grid_sync, import_xmltv_from_bytes, EpgGridParams, EpgGridResponse,
};
use stalker_pulse_lib::models::{ChannelItem, PagedChannelResponse};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use uuid::Uuid;

struct TempBenchDir {
    path: PathBuf,
}

impl TempBenchDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("stalker_pulse_{label}_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create temp bench dir");
        Self { path }
    }

    fn db_path(&self) -> PathBuf {
        self.path.join("catalog.db")
    }
}

impl Drop for TempBenchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug, Clone)]
struct Stats {
    median_ms: f64,
    p95_ms: f64,
    max_ms: f64,
    rows: usize,
    payload_bytes: usize,
}

fn compute_stats(mut samples_ms: Vec<f64>, rows: usize, payload_bytes: usize) -> Stats {
    samples_ms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = samples_ms.len().max(1);
    let median_ms = samples_ms[n / 2];
    let p95_idx = ((n as f64) * 0.95).ceil() as usize;
    let p95_ms = samples_ms[p95_idx.saturating_sub(1).min(n - 1)];
    let max_ms = *samples_ms.last().unwrap_or(&0.0);
    Stats {
        median_ms,
        p95_ms,
        max_ms,
        rows,
        payload_bytes,
    }
}

fn bench<T: Serialize, F: FnMut() -> T>(
    label: &str,
    warmup: usize,
    iters: usize,
    count_rows: impl Fn(&T) -> usize,
    mut f: F,
) -> Stats {
    for _ in 0..warmup {
        let _ = std::hint::black_box(f());
    }
    let mut times = Vec::with_capacity(iters);
    let mut last_rows = 0usize;
    let mut last_bytes = 0usize;
    for i in 0..iters {
        let start = Instant::now();
        let val = std::hint::black_box(f());
        let elapsed = start.elapsed();
        times.push(elapsed.as_secs_f64() * 1000.0);
        if i == iters - 1 {
            last_rows = count_rows(&val);
            last_bytes = serde_json::to_vec(&val).map(|v| v.len()).unwrap_or(0);
        }
    }
    let stats = compute_stats(times, last_rows, last_bytes);
    println!(
        "{:<44} | med {:>8.2} ms | p95 {:>8.2} ms | max {:>8.2} ms | rows {:>6} | json {:>9} B",
        label, stats.median_ms, stats.p95_ms, stats.max_ms, stats.rows, stats.payload_bytes
    );
    stats
}

fn generate_raw_groups(provider_idx: usize) -> Vec<String> {
    let prefixes = [
        "BE |", "BE:", "FR |", "FR:", "UK:", "UK |", "AR |", "TN |", "[DE]", "ES |",
    ];
    let genres = [
        "Sports",
        "Sport HD",
        "Cinema",
        "Movies",
        "News",
        "Kids",
        "Documentary",
        "General",
        "Music",
        "Entertainment",
    ];
    let mut out = Vec::new();
    for (pi, p) in prefixes.iter().enumerate() {
        for (gi, g) in genres.iter().enumerate() {
            if (pi + gi + provider_idx) % 2 == 0 {
                out.push(format!("{p} {g}"));
            }
        }
    }
    // Add accented & duplicate-meaning groups for category unification.
    out.push("FR | Télévision".to_string());
    out.push("FR | Cinéma HD".to_string());
    out.push("BE | Télé".to_string());
    out.push("AR | رياضة".to_string());
    out.push("AR | أخبار".to_string());
    out.push("UK: Live Sports FHD".to_string());
    out.push("BE | Général".to_string());
    out
}

fn generate_channels(provider_idx: usize, count: usize, groups: &[String]) -> Vec<(ChannelItem, String)> {
    let templates: &[(&str, &str)] = &[
        ("BE| La Une", "BE | Général"),
        ("FR| La Une", "FR | Général"),
        ("FR| Claire Une", "FR | Général"),
        ("FR| Fortune TV", "FR | Général"),
        ("BE| RTL TVI", "BE | Général"),
        ("FR| Télé Cinéma Premier", "FR | Cinéma HD"),
        ("FR| Canal+ Sport", "FR | Sports"),
        ("FR| Chaîne Info", "FR | News"),
        ("UK: Sky Cinema Action", "UK: Movies"),
        ("UK: Sky Sport Main Event", "UK: Live Sports FHD"),
        ("UK: BBC News", "UK: News"),
        ("AR| بي إن سبورت", "AR | رياضة"),
        ("AR| الجزيرة الإخبارية", "AR | أخبار"),
        ("AR| الأولى الوطنية", "TN | General"),
        ("DE| Das Erste", "[DE] General"),
        ("ES| Cine Estrellas", "ES | Cinema"),
        ("FR| Gulli Kids", "FR | Kids"),
        ("UK: Discovery Wild", "UK: Documentary"),
        ("BE| Club RTL", "BE | Entertainment"),
    ];
    let variants = ["HD", "FHD", "4K", "H265 50FPS Backup"];
    let mut out = Vec::with_capacity(count);
    let mut idx = 0usize;
    let mut group_id = 0usize;

    while out.len() < count {
        let feed_count = (group_id % 4) + 1; // mix of 1–4 feed groups
        let (base_name, default_group) = templates[group_id % templates.len()];
        let num = group_id + 1;
        let grp = if group_id % 3 == 0 {
            default_group.to_string()
        } else {
            groups[group_id % groups.len()].clone()
        };
        for f in 0..feed_count {
            if out.len() >= count {
                break;
            }
            idx += 1;
            let remote_id = format!("{}_{}", provider_idx + 1, idx);
            let variant = variants[f % variants.len()];
            let name = format!("{base_name} {num} {variant}");
            let has_archive = (idx % 3) == 0;
            let logo = if idx % 10 < 7 {
                Some(format!("https://cdn.example.invalid/logos/{remote_id}.png"))
            } else {
                None
            };
            let epg_id = if idx % 5 < 3 {
                Some(format!("epg.{group_id}"))
            } else {
                None
            };
            let ch = ChannelItem {
                id: remote_id.clone(),
                number: idx.to_string(),
                name,
                logo,
                category_id: format!("cat_{}", group_id % groups.len()),
                cmd: format!("http://stream.example.invalid/live/{remote_id}.ts"),
                has_archive,
                archive_duration_hours: if has_archive { Some(72) } else { None },
                canonical_id: None,
                epg_id,
                feed_count: 1,
                feeds: Vec::new(),
                best_resolution_label: None,
                best_is_fake_4k: false,
            };
            let feed_group = if f == 3 {
                format!("{grp} Backup")
            } else {
                grp.clone()
            };
            out.push((ch, feed_group));
        }
        group_id += 1;
    }
    out
}

fn seed_telemetry(conn: &mut Connection) {
    let tx = conn.transaction().expect("telemetry tx");
    let ids: Vec<(String, Option<i64>)> = {
        let mut stmt = tx
            .prepare("SELECT id, advertised_res FROM provider_channels WHERE is_active = 1")
            .expect("prep telemetry seed select");
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("exec telemetry seed select")
            .filter_map(Result::ok)
            .collect()
    };
    {
        let mut ins = tx
            .prepare_cached(
                "INSERT OR REPLACE INTO probe_telemetry
                    (provider_channel_id, status, width, height, fps, video_codec, audio_codec,
                     bitrate_bps, source, last_probed_at, last_alive_at, consecutive_failures,
                     cooldown_until, last_error, latency_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'h264', 'aac', 4500000, 'mpv_passive',
                         1766700000, 1766700000, ?6, 0, NULL, ?7)",
            )
            .expect("prep telemetry ins");
        for (i, (pc_id, adv_res)) in ids.into_iter().enumerate() {
            if i % 2 != 0 {
                continue;
            }
            let (status, w, h, fps, fails, lat) = match i % 10 {
                0 => ("alive", Some(1920i64), Some(1080i64), Some(50.0f64), 0i64, Some(180i64)),
                2 => ("alive", Some(1280), Some(720), Some(25.0), 0, Some(240)),
                4 => (
                    "alive",
                    Some(3840),
                    Some(if adv_res.unwrap_or(0) >= 2160 { 720 } else { 2160 }),
                    Some(50.0),
                    0,
                    Some(310),
                ),
                6 => ("dead", None, None, None, 3, None),
                _ => ("alive", Some(1920), Some(1080), Some(25.0), 0, Some(210)),
            };
            ins.execute(params![pc_id, status, w, h, fps, fails, lat])
                .expect("insert telemetry");
        }
    }
    tx.commit().expect("commit telemetry tx");
}

fn dump_explain(conn: &Connection, label: &str, sql: &str, bind: &[&dyn rusqlite::ToSql]) {
    let explain_sql = format!("EXPLAIN QUERY PLAN {sql}");
    let mut stmt = conn.prepare(&explain_sql).expect("prepare explain");
    let lines: Vec<String> = stmt
        .query_map(bind, |r| {
            let id: i64 = r.get(0)?;
            let parent: i64 = r.get(1)?;
            let detail: String = r.get(3)?;
            Ok(format!("  [{id}->{parent}] {detail}"))
        })
        .expect("run explain")
        .filter_map(Result::ok)
        .collect();
    let has_scan = lines.iter().any(|l| l.contains("SCAN "));
    let has_temp_btree = lines.iter().any(|l| l.contains("USE TEMP B-TREE"));
    let mut flags = Vec::new();
    if has_scan {
        flags.push("SCAN");
    }
    if has_temp_btree {
        flags.push("TEMP_BTREE");
    }
    let flag_str = if flags.is_empty() {
        "OK".to_string()
    } else {
        format!("FLAG({})", flags.join(","))
    };
    println!("\n[EQP] {label} -> {flag_str}");
    for l in lines {
        println!("{l}");
    }
}

#[test]
#[ignore]
fn perf_bench_full_backend_suite() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let temp = TempBenchDir::new("perf_bench");
    let db_path = temp.db_path();

    println!("=========================================================================");
    println!("Stalker Pulse Full Backend Benchmark Suite (2 providers, 25,000 channels)");
    println!("=========================================================================");

    // --- 1. Startup / DB init + idempotent migrations (cold + repeat) ---
    let t_cold = Instant::now();
    let db = CatalogDb::open(&db_path).expect("cold open");
    let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
    println!("\n--- 1. Startup / DB Init & Migrations ---");
    println!(
        "{:<44} | med {:>8.2} ms",
        "CatalogDb::open (cold create)", cold_ms
    );

    let compile_opts: Vec<String> = rt
        .block_on(db.with_conn(|conn| Ok(sqlite_compile_options(conn))))
        .unwrap();
    let has_fts5 = compile_opts
        .iter()
        .any(|o| o.eq_ignore_ascii_case("ENABLE_FTS5"));
    println!("SQLite ENABLE_FTS5 compiled in: {has_fts5}");

    let p1_groups = generate_raw_groups(0);
    let p2_groups = generate_raw_groups(1);
    let p1_channels = generate_channels(0, 12_500, &p1_groups);
    let p2_channels = generate_channels(1, 12_500, &p2_groups);

    // --- 2. Normalizers across 25,000 strings ---
    println!("\n--- 2. Normalizers (25,000 strings) ---");
    let all_pairs: Vec<(&str, &str)> = p1_channels
        .iter()
        .chain(p2_channels.iter())
        .map(|(ch, grp)| (ch.name.as_str(), grp.as_str()))
        .collect();
    let t_cnorm = Instant::now();
    let mut cnorm_acc = 0usize;
    for (name, grp) in &all_pairs {
        cnorm_acc += std::hint::black_box(normalize_channel(name, grp)).tokens.len();
    }
    let cnorm_ms = t_cnorm.elapsed().as_secs_f64() * 1000.0;
    println!(
        "{:<44} | {:>8.2} ms | {:>10.0} items/sec (acc={cnorm_acc})",
        "channel_normalizer (25k)",
        cnorm_ms,
        25_000.0 / (cnorm_ms / 1000.0)
    );

    let t_catnorm = Instant::now();
    let mut catnorm_acc = 0usize;
    for (_, grp) in &all_pairs {
        catnorm_acc += std::hint::black_box(normalize_category(grp))
            .normalized_key
            .len();
    }
    let catnorm_ms = t_catnorm.elapsed().as_secs_f64() * 1000.0;
    println!(
        "{:<44} | {:>8.2} ms | {:>10.0} items/sec (acc={catnorm_acc})",
        "category_normalizer (25k)",
        catnorm_ms,
        25_000.0 / (catnorm_ms / 1000.0)
    );

    // --- 3. Full catalog upsert/sync + category unification + auto-matching ---
    println!("\n--- 3. Catalog Sync / Upsert / Matching (25k) ---");
    rt.block_on(async {
        db.with_conn(|conn| {
            upsert_provider_sync(conn, "p1", "Provider Alpha", "stalker", "p1")?;
            upsert_provider_sync(conn, "p2", "Provider Beta", "xtream", "p2")?;
            Ok(())
        })
        .await
        .unwrap();

        let t_cat_sync = Instant::now();
        let p1g = p1_groups.clone();
        let p2g = p2_groups.clone();
        db.with_conn(move |conn| {
            sync_provider_categories_sync(conn, "p1", "live", &p1g)?;
            sync_provider_categories_sync(conn, "p2", "live", &p2g)?;
            Ok(())
        })
        .await
        .unwrap();
        println!(
            "{:<44} | {:>8.2} ms",
            "sync_provider_categories (both providers)",
            t_cat_sync.elapsed().as_secs_f64() * 1000.0
        );

        let t_upsert = Instant::now();
        let p1c = p1_channels.clone();
        let p2c = p2_channels.clone();
        let inserted = db
            .with_conn(move |conn| {
                let n1 = upsert_live_channels_with_options_sync(conn, "p1", &p1c, true, true)?;
                let n2 = upsert_live_channels_with_options_sync(conn, "p2", &p2c, true, true)?;
                Ok(n1 + n2)
            })
            .await
            .unwrap();
        println!(
            "{:<44} | {:>8.2} ms | rows {:>6}",
            "upsert_live_channels (25k, auto-merge ON)",
            t_upsert.elapsed().as_secs_f64() * 1000.0,
            inserted
        );

        let t_tel = Instant::now();
        db.with_conn(|conn| {
            seed_telemetry(conn);
            Ok(())
        })
        .await
        .unwrap();
        println!(
            "{:<44} | {:>8.2} ms",
            "seed_probe_telemetry (12.5k probed)",
            t_tel.elapsed().as_secs_f64() * 1000.0
        );

        let t_match = Instant::now();
        let summary = run_channel_matching(&db, MatcherConfig::default())
            .await
            .unwrap();
        println!(
            "{:<44} | {:>8.2} ms | buckets {} | pairs {} | exact {} | fuzzy {} | cands {}",
            "run_channel_matching (25k)",
            t_match.elapsed().as_secs_f64() * 1000.0,
            summary.buckets_scanned,
            summary.pairs_compared,
            summary.auto_exact,
            summary.auto_fuzzy,
            summary.candidates_added
        );
    });

    // Measure repeat open on populated 25k DB
    let t_repeat = Instant::now();
    let _db2 = CatalogDb::open(&db_path).expect("repeat open");
    let repeat_ms = t_repeat.elapsed().as_secs_f64() * 1000.0;
    println!(
        "{:<44} | {:>8.2} ms",
        "CatalogDb::open (repeat 25k DB)", repeat_ms
    );

    // Grab representative IDs for queries
    let (sample_unified_cat_id, sample_group, sample_canon_id, sample_remote_id) = rt
        .block_on(db.with_conn(|conn| {
            let cats = get_unified_categories_sync(conn, "p1", "live", false)?;
            let best_cat = cats
                .iter()
                .max_by_key(|c| c.canonical_channel_count)
                .map(|c| c.id)
                .unwrap();
            let grp: String = conn
                .query_row(
                    "SELECT group_name FROM provider_channels WHERE provider_id = 'p1' AND is_active = 1 GROUP BY group_name ORDER BY COUNT(*) DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let (cid, rid): (String, String) = conn
                .query_row(
                    "SELECT canonical_channel_id, remote_id FROM provider_channels WHERE provider_id = 'p1' AND is_active = 1 LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            Ok((best_cat, grp, cid, rid))
        }))
        .unwrap();

    // --- 4. Channel List Queries ---
    println!("\n--- 4. Channel List Queries (merging ON vs OFF) ---");
    rt.block_on(db.with_conn(move |conn| {
        bench(
            "list_unified_categories(hidden=false)",
            2,
            7,
            |v: &Vec<_>| v.len(),
            || get_unified_categories_sync(conn, "p1", "live", false).unwrap(),
        );
        bench(
            "list_unified_categories(hidden=true)",
            2,
            7,
            |v: &Vec<_>| v.len(),
            || get_unified_categories_sync(conn, "p1", "live", true).unwrap(),
        );
        bench(
            "All Channels page 1 (merge=ON)",
            2,
            7,
            |r: &PagedChannelResponse| r.items.len(),
            || search_live_channels_sync(conn, "p1", "", &LiveCategoryFilter::All, true, 1, 50).unwrap(),
        );
        bench(
            "All Channels page 1 (merge=OFF)",
            2,
            7,
            |r: &PagedChannelResponse| r.items.len(),
            || search_live_channels_sync(conn, "p1", "", &LiveCategoryFilter::All, false, 1, 50).unwrap(),
        );
        bench(
            "Unified cat channels (merge=ON)",
            1,
            5,
            |v: &Vec<_>| v.len(),
            || get_channels_for_canonical_category_with_mode_sync(conn, sample_unified_cat_id, true).unwrap(),
        );
        bench(
            "Unified cat channels (merge=OFF)",
            1,
            5,
            |v: &Vec<_>| v.len(),
            || get_channels_for_canonical_category_with_mode_sync(conn, sample_unified_cat_id, false).unwrap(),
        );
        bench(
            "By Provider cat page 1 (merge=ON)",
            2,
            7,
            |r: &PagedChannelResponse| r.items.len(),
            || search_live_channels_sync(conn, "p1", "", &LiveCategoryFilter::ProviderGroup(sample_group.clone()), true, 1, 50).unwrap(),
        );
        bench(
            "By Provider cat page 1 (merge=OFF)",
            2,
            7,
            |r: &PagedChannelResponse| r.items.len(),
            || search_live_channels_sync(conn, "p1", "", &LiveCategoryFilter::ProviderGroup(sample_group.clone()), false, 1, 50).unwrap(),
        );

        // --- 5. Search Queries ---
        println!("\n--- 5. Search Queries (merging ON vs OFF) ---");
        let queries = [
            "",
            "m",
            "be",
            "cinema",
            "une",
            "la une",
            "sport",
            "be| la une",
            "télé",
            "zzzxxyy",
        ];
        for q in queries {
            bench(
                &format!("search '{q}' (merge=ON)"),
                1,
                5,
                |r: &PagedChannelResponse| r.total_items,
                || search_live_channels_sync(conn, "p1", q, &LiveCategoryFilter::All, true, 1, 50).unwrap(),
            );
            bench(
                &format!("search '{q}' (merge=OFF)"),
                1,
                5,
                |r: &PagedChannelResponse| r.total_items,
                || search_live_channels_sync(conn, "p1", q, &LiveCategoryFilter::All, false, 1, 50).unwrap(),
            );
        }

        // Assert short tokens in 'la une' and 'be| la une' do NOT collapse to 'une'.
        for merge_mode in [true, false] {
            let total_une = search_live_channels_sync(conn, "p1", "une", &LiveCategoryFilter::All, merge_mode, 1, 50)
                .unwrap()
                .total_items;
            let total_la_une = search_live_channels_sync(conn, "p1", "la une", &LiveCategoryFilter::All, merge_mode, 1, 50)
                .unwrap()
                .total_items;
            let total_be_la_une = search_live_channels_sync(conn, "p1", "be| la une", &LiveCategoryFilter::All, merge_mode, 1, 50)
                .unwrap()
                .total_items;
            assert!(
                total_une > total_la_une && total_la_une > total_be_la_une && total_be_la_une > 0,
                "Expected strictly decreasing counts for merge={merge_mode}: une={total_une}, la une={total_la_une}, be| la une={total_be_la_une}"
            );
        }

        bench(
            "get_canonical_channel_for_remote (feeds)",
            2,
            9,
            |v: &Option<ChannelItem>| v.as_ref().map(|c| c.feed_count).unwrap_or(0),
            || stalker_pulse_lib::catalog_db::get_canonical_channel_for_remote_sync(conn, "p1", &sample_remote_id).unwrap(),
        );

        // --- 7. EXPLAIN QUERY PLAN Dump ---
        println!("\n--- 7. EXPLAIN QUERY PLAN Dump ---");
        dump_explain(
            conn,
            "search_all (pc + cc join)",
            "SELECT pc.id, pc.remote_id, pc.canonical_channel_id, pc.raw_name, pc.normalized_name, pc.group_name, pc.display_number, pc.logo_url, pc.cmd, pc.has_catchup, pc.archive_duration_hours, pc.epg_id, cc.display_name
             FROM provider_channels pc
             INNER JOIN canonical_channels cc ON cc.id = pc.canonical_channel_id
             WHERE pc.provider_id = ?1 AND cc.provider_id = ?1 AND pc.is_active = 1",
            &[&"p1"],
        );
        dump_explain(
            conn,
            "search_provider_group",
            "SELECT pc.id, pc.remote_id, pc.canonical_channel_id, pc.raw_name
             FROM provider_channels pc
             INNER JOIN canonical_channels cc ON cc.id = pc.canonical_channel_id
             WHERE pc.provider_id = ?1 AND cc.provider_id = ?1 AND pc.is_active = 1 AND LOWER(TRIM(pc.group_name)) = LOWER(?2)",
            &[&"p1", &sample_group],
        );
        dump_explain(
            conn,
            "unified_category_channels",
            "WITH members AS (
                SELECT cc.id AS canon_id, cc.display_name AS display_name
                FROM canonical_channels cc
                WHERE cc.provider_id = ?2 AND cc.override_category_id = ?1
                  AND EXISTS (SELECT 1 FROM provider_channels pc_a WHERE pc_a.provider_id = ?2 AND pc_a.is_active = 1 AND pc_a.canonical_channel_id = cc.id)
                UNION
                SELECT cc.id AS canon_id, cc.display_name AS display_name
                FROM provider_categories pcat
                INNER JOIN provider_channels pc INDEXED BY idx_provider_channels_prov_active_group_canon
                    ON pc.provider_id = pcat.provider_id AND pc.is_active = 1 AND pc.group_name = pcat.raw_group
                INNER JOIN canonical_channels cc
                    ON cc.id = pc.canonical_channel_id AND cc.provider_id = ?2 AND cc.override_category_id IS NULL
                WHERE pcat.provider_id = ?2 AND pcat.scope = 'live' AND pcat.canonical_category_id = ?1
             )
             SELECT canon_id FROM members ORDER BY LOWER(display_name) ASC, canon_id ASC",
            &[&sample_unified_cat_id, &"p1"],
        );
        dump_explain(
            conn,
            "list_unified_categories",
            "WITH raw_counts AS (SELECT canonical_category_id AS cat_id, COUNT(*) AS cnt FROM provider_categories WHERE provider_id = ?1 AND scope = 'live' AND canonical_category_id IS NOT NULL AND hidden = 0 GROUP BY canonical_category_id),
             live_channel_members AS (
               SELECT cc.override_category_id AS cat_id, cc.id AS canon_id FROM canonical_channels cc WHERE cc.provider_id = ?1 AND cc.override_category_id IS NOT NULL AND EXISTS (SELECT 1 FROM provider_channels pc_a WHERE pc_a.canonical_channel_id = cc.id AND pc_a.provider_id = ?1 AND pc_a.is_active = 1)
               UNION
               SELECT pcat.canonical_category_id AS cat_id, pc.canonical_channel_id AS canon_id
               FROM provider_categories pcat
               INNER JOIN provider_channels pc INDEXED BY idx_provider_channels_prov_active_group_canon
                   ON pc.provider_id = pcat.provider_id AND pc.is_active = 1 AND pc.group_name = pcat.raw_group
               INNER JOIN canonical_channels cc
                   ON cc.id = pc.canonical_channel_id AND cc.provider_id = ?1 AND cc.override_category_id IS NULL
               WHERE pcat.provider_id = ?1 AND pcat.scope = 'live' AND pcat.canonical_category_id IS NOT NULL AND pcat.hidden = 0
             ),
             channel_counts AS (SELECT cat_id, COUNT(DISTINCT canon_id) AS cnt FROM live_channel_members GROUP BY cat_id)
             SELECT cat.id, COALESCE(ch.cnt, 0), COALESCE(rc.cnt, 0) FROM canonical_categories cat LEFT JOIN channel_counts ch ON ch.cat_id = cat.id LEFT JOIN raw_counts rc ON rc.cat_id = cat.id WHERE cat.provider_id = ?1 AND cat.scope = 'live' AND cat.hidden = 0 AND COALESCE(ch.cnt, 0) > 0 ORDER BY cat.sort_order ASC, LOWER(cat.display_name) ASC, cat.id ASC",
            &[&"p1"],
        );
        dump_explain(
            conn,
            "load_canonical_feeds_batch",
            "SELECT cc.id, pc.id FROM canonical_channels cc INNER JOIN provider_channels pc ON pc.canonical_channel_id = cc.id AND pc.provider_id = cc.provider_id AND pc.is_active = 1 LEFT JOIN providers p ON p.id = pc.provider_id LEFT JOIN probe_telemetry pt ON pt.provider_channel_id = pc.id WHERE cc.id IN (?1)",
            &[&sample_canon_id],
        );
        if has_fts5 {
            dump_explain(
                conn,
                "search_fts_trigram (3+ char)",
                "SELECT pc.id, pc.remote_id, pc.canonical_channel_id
                 FROM provider_channels_fts fts
                 INNER JOIN provider_channels pc ON pc.rowid = fts.rowid
                 INNER JOIN canonical_channels cc ON cc.id = pc.canonical_channel_id
                 WHERE provider_channels_fts MATCH ?1
                   AND pc.provider_id = ?2
                   AND cc.provider_id = ?2
                   AND pc.is_active = 1",
                &[&"\"cinema\"", &"p1"],
            );
        }
        dump_explain(
            conn,
            "all_channels_paged_merge_on",
            "SELECT cc.id FROM canonical_channels cc
             WHERE cc.provider_id = ?1
               AND EXISTS (SELECT 1 FROM provider_channels pc WHERE pc.provider_id = ?1 AND pc.is_active = 1 AND pc.canonical_channel_id = cc.id)
             ORDER BY LOWER(cc.display_name) ASC, cc.id ASC
             LIMIT 50 OFFSET 0",
            &[&"p1"],
        );

        // --- 6. Bulk Operations ---
        println!("\n--- 6. Bulk Operations ---");
        bench(
            "assign_channel_category",
            2,
            9,
            |_| 1,
            || {
                assign_channel_category_sync(conn, &sample_canon_id, Some(sample_unified_cat_id))
                    .unwrap();
                assign_channel_category_sync(conn, &sample_canon_id, None).unwrap();
            },
        );
        bench(
            "get_channel_audio_prefs",
            2,
            9,
            |_| 1,
            || get_channel_audio_prefs_sync(conn, &sample_canon_id).unwrap(),
        );

        let t_unmerge_ch = Instant::now();
        let uch = unmerge_all_channels_sync(conn, Some("p1")).unwrap();
        let uch_ms = t_unmerge_ch.elapsed().as_secs_f64() * 1000.0;
        println!(
            "{:<44} | {:>8.2} ms | groups {} | feeds {}",
            "unmerge_all_channels (p1)", uch_ms, uch.affected_groups, uch.affected_feeds
        );

        let t_unmerge_cat = Instant::now();
        let ucat = unmerge_all_categories_sync(conn, Some("p1"), Some("live")).unwrap();
        let ucat_ms = t_unmerge_cat.elapsed().as_secs_f64() * 1000.0;
        println!(
            "{:<44} | {:>8.2} ms | groups {} | feeds {}",
            "unmerge_all_categories (p1, live)", ucat_ms, ucat.affected_groups, ucat.affected_feeds
        );

        let _ = Duration::from_secs(0);
        Ok(())
    })).unwrap();

    println!("=========================================================================");
}

fn build_synthetic_xmltv(channel_count: usize, progs_per_channel: usize, base_epoch: i64) -> Vec<u8> {
    use chrono::{TimeZone, Utc};
    let mut xml = String::with_capacity(channel_count * progs_per_channel * 180);
    xml.push_str(r#"<?xml version="1.0" encoding="UTF-8"?><tv>"#);
    for c in 0..channel_count {
        xml.push_str(&format!(
            "<channel id=\"epg.{c}\"><display-name>Channel {c} HD</display-name></channel>"
        ));
    }
    let categories = ["Sports", "Movies", "News", "Documentary", "Entertainment"];
    for c in 0..channel_count {
        for p in 0..progs_per_channel {
            let start = base_epoch + (p as i64) * 1800; // 30-min slots
            let stop = start + 1800;
            let s_str = Utc
                .timestamp_opt(start, 0)
                .single()
                .unwrap()
                .format("%Y%m%d%H%M%S +0000");
            let e_str = Utc
                .timestamp_opt(stop, 0)
                .single()
                .unwrap()
                .format("%Y%m%d%H%M%S +0000");
            let cat = categories[(c + p) % categories.len()];
            xml.push_str(&format!(
                "<programme start=\"{s_str}\" stop=\"{e_str}\" channel=\"epg.{c}\">\
                 <title>Show {c}-{p}</title>\
                 <desc>Detailed description for synthetic programme {c}-{p} with extra text for payload size check.</desc>\
                 <category>{cat}</category></programme>"
            ));
        }
    }
    xml.push_str("</tv>");
    xml.into_bytes()
}

#[test]
#[ignore]
fn perf_bench_custom_epg_50k() {
    use chrono::NaiveDateTime;

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let temp = TempBenchDir::new("epg_bench");
    let db = CatalogDb::open(temp.db_path()).expect("open epg bench db");

    let base_epoch = NaiveDateTime::parse_from_str("20261226120000", "%Y%m%d%H%M%S")
        .unwrap()
        .and_utc()
        .timestamp();
    let num_epg_channels = 500usize;
    let progs_per_channel = 100usize; // 50,000 programmes (~50h span)

    let groups = generate_raw_groups(0);
    let channels = generate_channels(0, 2_000, &groups);
    let xml_bytes = build_synthetic_xmltv(num_epg_channels, progs_per_channel, base_epoch);

    println!("=========================================================================");
    println!(
        "Custom EPG Benchmark (50,000 programmes, {} bytes XML, 50ch x 4h window)",
        xml_bytes.len()
    );
    println!("=========================================================================");

    rt.block_on(async {
        db.with_conn(move |conn| {
            upsert_provider_sync(conn, "p1", "Provider Alpha", "stalker", "p1")?;
            upsert_live_channels_with_options_sync(conn, "p1", &channels, true, false)?;
            conn.execute(
                "INSERT INTO epg_sources (id, name, source_type, location, enabled, priority, tz_offset_min, last_status)
                 VALUES ('src_bench', 'Bench XMLTV', 'url', 'https://bench.example.invalid/epg.xml', 1, 10, 0, 'idle')",
                [],
            )
            .map_err(|e| e.to_string())?;

            let t_imp = Instant::now();
            let stats = import_xmltv_from_bytes(conn, "src_bench", &xml_bytes, 0, base_epoch)?;
            let imp_ms = t_imp.elapsed().as_secs_f64() * 1000.0;
            println!(
                "{:<44} | {:>8.2} ms | ch {:>4} | prog {:>6} | matched {:>5}",
                "XMLTV streaming import (50k)",
                imp_ms,
                stats.channel_count,
                stats.programme_count,
                stats.auto_matched_count
            );

            let win_start = base_epoch;
            let win_end = base_epoch + 4 * 3600;
            bench(
                "get_epg_grid (50ch x 4h, merge=ON)",
                2,
                11,
                |r: &EpgGridResponse| r.rows.iter().map(|row| row.programs.len()).sum(),
                || {
                    get_epg_grid_sync(
                        conn,
                        "p1",
                        &EpgGridParams {
                            limit: 50,
                            offset: 0,
                            scope_type: "all".into(),
                            scope_value: None,
                            channel_merging_enabled: true,
                            search: None,
                            category_hint: None,
                            window_start_utc: win_start,
                            window_end_utc: win_end,
                        },
                    )
                    .unwrap()
                },
            );
            bench(
                "get_epg_grid (50ch x 4h, merge=OFF)",
                2,
                11,
                |r: &EpgGridResponse| r.rows.iter().map(|row| row.programs.len()).sum(),
                || {
                    get_epg_grid_sync(
                        conn,
                        "p1",
                        &EpgGridParams {
                            limit: 50,
                            offset: 0,
                            scope_type: "all".into(),
                            scope_value: None,
                            channel_merging_enabled: false,
                            search: None,
                            category_hint: None,
                            window_start_utc: win_start,
                            window_end_utc: win_end,
                        },
                    )
                    .unwrap()
                },
            );
            Ok(())
        })
        .await
        .unwrap();
    });

    println!("=========================================================================");
}
