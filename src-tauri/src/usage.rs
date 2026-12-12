use crate::{agents, codex, storage::Store};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Providers whose reported `input_tokens` excludes `cached_tokens`
/// (so total prompt input = `input_tokens + cached_tokens`).
pub fn cached_is_separate(provider_kind: &str) -> bool {
    matches!(
        provider_kind,
        "gemini" | "antigravity" | "claude" | "deepseek" | "trae"
    )
}

pub fn effective_input_tokens(provider_kind: &str, input_tokens: i64, cached_tokens: i64) -> i64 {
    let inp = input_tokens.max(0);
    let cached = cached_tokens.max(0);
    if cached_is_separate(provider_kind) {
        inp + cached
    } else {
        inp.max(cached)
    }
}

pub fn estimate_cost_usd(
    provider_kind: &str,
    model: &str,
    input_tokens: i64,
    output_tokens: i64,
    cached_tokens: i64,
) -> f64 {
    let lower = model.to_lowercase();
    let (in_per_m, cached_per_m, out_per_m) = match provider_kind {
        "codex" => {
            if lower.contains("mini") || lower.contains("spark") {
                (0.25, 0.0625, 2.0)
            } else {
                (1.75, 0.44, 14.0)
            }
        }
        "deepseek" => (0.27, 0.07, 1.10),
        "gemini" => {
            if lower.contains("flash") {
                (0.15, 0.0375, 0.60)
            } else {
                (1.25, 0.3125, 10.0)
            }
        }
        "antigravity" => {
            if lower.contains("haiku") {
                (0.80, 0.08, 4.0)
            } else if lower.contains("opus") {
                (15.0, 1.50, 75.0)
            } else if lower.contains("claude") || lower.contains("sonnet") {
                (3.0, 0.30, 15.0)
            } else if lower.contains("flash") {
                (0.15, 0.0375, 0.60)
            } else {
                (1.25, 0.3125, 10.0)
            }
        }
        "claude" => {
            if lower.contains("haiku") {
                (0.80, 0.08, 4.0)
            } else if lower.contains("opus") {
                (15.0, 1.50, 75.0)
            } else {
                (3.0, 0.30, 15.0)
            }
        }
        "trae" => {
            if lower.contains("doubao") {
                (0.11, 0.03, 0.30)
            } else if lower.contains("deepseek") {
                (0.27, 0.07, 1.10)
            } else if lower.contains("haiku") {
                (0.80, 0.08, 4.0)
            } else if lower.contains("opus") {
                (15.0, 1.50, 75.0)
            } else if lower.contains("claude") || lower.contains("sonnet") {
                (3.0, 0.30, 15.0)
            } else {
                (0.50, 0.10, 2.00)
            }
        }
        _ => (1.0, 0.25, 4.0),
    };
    let (non_cached, cached) = if cached_is_separate(provider_kind) {
        (input_tokens.max(0), cached_tokens.max(0))
    } else {
        let c = cached_tokens.max(0).min(input_tokens.max(0));
        ((input_tokens - c).max(0), c)
    };
    (non_cached as f64 * in_per_m
        + cached as f64 * cached_per_m
        + output_tokens.max(0) as f64 * out_per_m)
        / 1_000_000.0
}

fn infer_scope_kind(connection: &Connection, conversation_id: &str) -> &'static str {
    if conversation_id.is_empty() {
        return "private";
    }
    let is_group: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM groups WHERE id=?1) OR EXISTS(SELECT 1 FROM group_sessions WHERE id=?1)",
            [conversation_id],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if is_group {
        "group"
    } else {
        "private"
    }
}

pub fn record(
    database: &Path,
    agent_id: &str,
    provider_kind: &str,
    model: &str,
    conversation_id: &str,
    input_tokens: i64,
    output_tokens: i64,
    cached_tokens: i64,
    context_window: i64,
    status: &str,
) {
    let Ok(connection) = (Store {
        path: database.to_path_buf(),
    })
    .connect() else {
        return;
    };
    let scope_kind = infer_scope_kind(&connection, conversation_id);
    let cost_usd = estimate_cost_usd(
        provider_kind,
        model,
        input_tokens,
        output_tokens,
        cached_tokens,
    );
    let _ = connection.execute(
        "INSERT INTO usage_records(id, agent_id, provider_kind, model, conversation_id, scope_kind, input_tokens, output_tokens, cached_tokens, cost_usd, status, created_at, context_window)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            uuid::Uuid::new_v4().to_string(),
            agent_id,
            provider_kind,
            model,
            conversation_id,
            scope_kind,
            input_tokens.max(0),
            output_tokens.max(0),
            cached_tokens.max(0),
            cost_usd,
            status,
            now_unix(),
            context_window.max(0),
        ],
    );
}

fn classify_window(window_mins: i64) -> (&'static str, &'static str) {
    if window_mins > 0 && window_mins <= 360 {
        ("five_hour", "5 小时滚动限额")
    } else if window_mins >= 1440 {
        ("weekly", "每周限额")
    } else {
        ("custom", "周期限额")
    }
}

fn parse_window(raw: &Value) -> Option<Value> {
    if raw.is_null() {
        return None;
    }
    let used_pct = raw["usedPercent"].as_f64()?;
    let window_mins = raw["windowDurationMins"].as_i64().unwrap_or(0);
    let resets_at = raw["resetsAt"].as_i64();
    let remaining_pct = (100.0 - used_pct).clamp(0.0, 100.0);
    let (kind, label) = classify_window(window_mins);
    Some(json!({
        "kind": kind,
        "label": label,
        "usedPercent": used_pct,
        "remainingPercent": remaining_pct,
        "windowDurationMins": window_mins,
        "resetsAt": resets_at,
    }))
}

pub fn parse_codex_rate_limits(raw: &Value) -> Value {
    let rl = &raw["rateLimits"];
    let mut windows = Vec::new();
    if let Some(w) = parse_window(&rl["primary"]) {
        windows.push(w);
    }
    if let Some(w) = parse_window(&rl["secondary"]) {
        windows.push(w);
    }
    let reset_credits = raw["rateLimitResetCredits"]["availableCount"]
        .as_i64()
        .unwrap_or(0);
    json!({
        "available": !rl.is_null(),
        "planType": rl["planType"].as_str(),
        "windows": windows,
        "credits": rl["credits"],
        "resetCreditsCount": reset_credits,
    })
}

pub fn dashboard(store: &Store, codex_rt: &codex::Runtime, days: u32) -> Result<Value, String> {
    let range_days = days.clamp(1, 90) as i64;
    let now = now_unix();

    let agent_list = agents::list(store)?;
    let codex_ready = agent_list
        .iter()
        .any(|a| a.provider_kind == "codex" && a.enabled && a.availability == "ready");

    let codex_limits = if codex_ready {
        match codex_rt.rate_limits(store) {
            Ok(raw) => parse_codex_rate_limits(&raw),
            Err(err) => json!({
                "available": false,
                "error": err,
                "windows": [],
                "resetCreditsCount": 0,
            }),
        }
    } else {
        json!({
            "available": false,
            "windows": [],
            "resetCreditsCount": 0,
        })
    };

    let connection = store.connect()?;

    let today_since: i64 = connection
        .query_row(
            "SELECT CAST(strftime('%s', ?1, 'unixepoch', 'localtime', 'start of day', 'utc') AS INTEGER)",
            [now],
            |r| r.get(0),
        )
        .unwrap_or_else(|_| now - now.rem_euclid(86_400));
    let since = if range_days <= 1 {
        today_since
    } else {
        today_since - (range_days - 1) * 86_400
    };

    // Aggregate summary for the selected range
    let mut total_cost = 0.0_f64;
    let mut saved_cost = 0.0_f64;
    let mut total_in = 0_i64;
    let mut total_out = 0_i64;
    let mut total_cached = 0_i64;
    let mut total_turns = 0_i64;
    let mut group_turns = 0_i64;
    let mut private_turns = 0_i64;
    let mut completed_turns = 0_i64;
    let mut failed_turns = 0_i64;
    let mut active_day_set: BTreeMap<String, bool> = BTreeMap::new();

    let mut summary_stmt = connection
        .prepare(
            "SELECT
                provider_kind,
                model,
                scope_kind,
                input_tokens,
                output_tokens,
                cached_tokens,
                status,
                strftime('%Y-%m-%d', created_at, 'unixepoch', 'localtime')
             FROM usage_records
             WHERE created_at >= ?1",
        )
        .map_err(|e| e.to_string())?;
    let summary_rows = summary_stmt
        .query_map([since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    for row in summary_rows.flatten() {
        let (provider, model, scope, inp, out, cached, status, day_key) = row;
        total_turns += 1;
        if scope == "group" {
            group_turns += 1;
        } else {
            private_turns += 1;
        }
        if status == "completed" {
            completed_turns += 1;
        } else if matches!(status.as_str(), "failed" | "quota_exhausted" | "interrupted") {
            failed_turns += 1;
        }
        active_day_set.insert(day_key, true);
        let eff_in = effective_input_tokens(&provider, inp, cached);
        total_in += eff_in;
        total_out += out.max(0);
        total_cached += cached.max(0);
        let cost = estimate_cost_usd(&provider, &model, inp, out, cached);
        let uncached = estimate_cost_usd(&provider, &model, eff_in, out, 0);
        total_cost += cost;
        saved_cost += (uncached - cost).max(0.0);
    }

    let cache_hit_rate = if total_in > 0 {
        (total_cached as f64 / total_in as f64 * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };

    // Time-series: hourly when range_days == 1 ("今日"), otherwise daily up to min(range_days, 30)
    let is_hourly = range_days == 1;
    let granularity = if is_hourly { "hour" } else { "day" };
    let chart_days = range_days.min(30);
    let mut daily_map: BTreeMap<String, [f64; 6]> = BTreeMap::new();
    let mut daily_turns_map: BTreeMap<String, [i64; 6]> = BTreeMap::new();
    let mut daily_tokens_map: BTreeMap<String, [i64; 6]> = BTreeMap::new();

    if is_hourly {
        let current_hour: i64 = connection
            .query_row(
                "SELECT CAST(strftime('%H', ?1, 'unixepoch', 'localtime') AS INTEGER)",
                [now],
                |r| r.get(0),
            )
            .unwrap_or(23);
        let max_hour = current_hour.clamp(0, 23);
        for h in 0..=max_hour {
            let label = format!("{h:02}:00");
            daily_map.insert(label.clone(), [0.0; 6]);
            daily_turns_map.insert(label.clone(), [0; 6]);
            daily_tokens_map.insert(label, [0; 6]);
        }
    } else {
        for offset in (0..chart_days).rev() {
            let day_ts = today_since - offset * 86_400 + 43_200;
            let date_label: String = connection
                .query_row(
                    "SELECT strftime('%m-%d', ?1, 'unixepoch', 'localtime')",
                    [day_ts],
                    |r| r.get(0),
                )
                .unwrap_or_else(|_| String::from("--"));
            daily_map.entry(date_label.clone()).or_insert([0.0; 6]);
            daily_turns_map.entry(date_label.clone()).or_insert([0; 6]);
            daily_tokens_map.entry(date_label).or_insert([0; 6]);
        }
    }

    let series_since = if is_hourly {
        today_since
    } else {
        today_since - (chart_days - 1) * 86_400
    };
    let bucket_sql = if is_hourly {
        "SELECT
            strftime('%H:00', created_at, 'unixepoch', 'localtime') AS d,
            provider_kind,
            model,
            input_tokens,
            output_tokens,
            cached_tokens
         FROM usage_records
         WHERE created_at >= ?1"
    } else {
        "SELECT
            strftime('%m-%d', created_at, 'unixepoch', 'localtime') AS d,
            provider_kind,
            model,
            input_tokens,
            output_tokens,
            cached_tokens
         FROM usage_records
         WHERE created_at >= ?1"
    };
    let mut daily_stmt = connection.prepare(bucket_sql).map_err(|e| e.to_string())?;
    let daily_rows = daily_stmt
        .query_map([series_since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    for (date, provider, model, inp, out, cached) in daily_rows.flatten() {
        let idx = match provider.as_str() {
            "codex" => 0,
            "deepseek" => 1,
            "gemini" => 2,
            "claude" => 3,
            "antigravity" => 4,
            "trae" => 5,
            _ => continue,
        };
        let cost = estimate_cost_usd(&provider, &model, inp, out, cached);
        let tokens = effective_input_tokens(&provider, inp, cached) + out.max(0);
        if let Some(entry) = daily_map.get_mut(&date) {
            entry[idx] += cost;
        }
        if let Some(entry) = daily_turns_map.get_mut(&date) {
            entry[idx] += 1;
        }
        if let Some(entry) = daily_tokens_map.get_mut(&date) {
            entry[idx] += tokens;
        }
    }

    let daily: Vec<Value> = daily_map
        .into_iter()
        .map(|(date, costs)| {
            let turns = daily_turns_map.get(&date).copied().unwrap_or([0; 6]);
            let tokens = daily_tokens_map.get(&date).copied().unwrap_or([0; 6]);
            json!({
                "date": date,
                "codexCost": costs[0],
                "deepseekCost": costs[1],
                "geminiCost": costs[2],
                "claudeCost": costs[3],
                "antigravityCost": costs[4],
                "traeCost": costs[5],
                "codexTurns": turns[0],
                "deepseekTurns": turns[1],
                "geminiTurns": turns[2],
                "claudeTurns": turns[3],
                "antigravityTurns": turns[4],
                "traeTurns": turns[5],
                "codexTokens": tokens[0],
                "deepseekTokens": tokens[1],
                "geminiTokens": tokens[2],
                "claudeTokens": tokens[3],
                "antigravityTokens": tokens[4],
                "traeTokens": tokens[5],
            })
        })
        .collect();

    // Model breakdown
    let mut model_stmt = connection
        .prepare(
            "SELECT
                provider_kind,
                agent_id,
                model,
                COUNT(*),
                COALESCE(SUM(input_tokens), 0),
                COALESCE(SUM(output_tokens), 0),
                COALESCE(SUM(cached_tokens), 0)
             FROM usage_records
             WHERE created_at >= ?1
             GROUP BY provider_kind, agent_id, model",
        )
        .map_err(|e| e.to_string())?;
    let mut model_rows: Vec<(f64, i64, Value)> = model_stmt
        .query_map([since], |r| {
            let provider: String = r.get(0)?;
            let agent_id: String = r.get(1)?;
            let model: String = r.get(2)?;
            let turns: i64 = r.get(3)?;
            let raw_input: i64 = r.get(4)?;
            let output: i64 = r.get(5)?;
            let cached: i64 = r.get(6)?;
            let eff_input = effective_input_tokens(&provider, raw_input, cached);
            let cost = estimate_cost_usd(&provider, &model, raw_input, output, cached);
            let cache_pct = if eff_input > 0 {
                (cached.max(0) as f64 / eff_input as f64 * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            };
            Ok((
                cost,
                turns,
                json!({
                    "providerKind": provider,
                    "agentId": agent_id,
                    "model": model,
                    "turns": turns,
                    "inputTokens": eff_input,
                    "outputTokens": output.max(0),
                    "cachedTokens": cached.max(0),
                    "cacheHitRate": cache_pct,
                    "costUsd": cost,
                }),
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    model_rows.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.1.cmp(&a.1))
    });
    let models: Vec<Value> = model_rows.into_iter().map(|(_, _, v)| v).collect();

    // Per-agent summary
    let mut agent_stats: HashMap<String, (i64, i64, i64, i64, i64, f64, Option<i64>)> =
        HashMap::new();
    let mut agent_stmt = connection
        .prepare(
            "SELECT
                agent_id,
                provider_kind,
                model,
                input_tokens,
                output_tokens,
                cached_tokens,
                status,
                created_at
             FROM usage_records
             WHERE created_at >= ?1",
        )
        .map_err(|e| e.to_string())?;
    let agent_rows = agent_stmt
        .query_map([since], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, i64>(7)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    for (agent_id, provider, model, inp, out, cached, status, created_at) in agent_rows.flatten() {
        let entry = agent_stats
            .entry(agent_id)
            .or_insert((0, 0, 0, 0, 0, 0.0, None));
        if created_at >= today_since {
            entry.0 += 1;
        }
        entry.1 += 1;
        entry.2 += effective_input_tokens(&provider, inp, cached);
        entry.3 += out.max(0);
        entry.4 += cached.max(0);
        entry.5 += estimate_cost_usd(&provider, &model, inp, out, cached);
        if status == "quota_exhausted" {
            entry.6 = Some(entry.6.map_or(created_at, |prev| prev.max(created_at)));
        }
    }

    let mut last_used_by_agent: HashMap<String, i64> = HashMap::new();
    if let Ok(mut last_stmt) = connection.prepare(
        "SELECT agent_id, MAX(created_at) FROM usage_records GROUP BY agent_id",
    ) {
        if let Ok(rows) = last_stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
            for (aid, ts) in rows.flatten() {
                last_used_by_agent.insert(aid, ts);
            }
        }
    }

    let agents_summary: Vec<Value> = agent_list
        .into_iter()
        .map(|a| {
            let s = agent_stats
                .get(&a.id)
                .copied()
                .unwrap_or((0, 0, 0, 0, 0, 0.0, None));
            let quota_exhausted_recent = s.6.is_some_and(|ts| now - ts < 5 * 3600)
                || a.error
                    .as_deref()
                    .is_some_and(|e| e.contains("quota_exhausted"));
            json!({
                "id": a.id,
                "displayName": a.display_name,
                "providerKind": a.provider_kind,
                "runtimeKind": a.runtime_kind,
                "connected": a.enabled && a.availability == "ready",
                "availability": a.availability,
                "turnsToday": s.0,
                "turnsRange": s.1,
                "inputTokens": s.2,
                "outputTokens": s.3,
                "cachedTokens": s.4,
                "costUsd": s.5,
                "quotaExhaustedRecent": quota_exhausted_recent,
                "lastQuotaErrorAt": s.6,
                "lastUsedAt": last_used_by_agent.get(&a.id).copied(),
            })
        })
        .collect();

    Ok(json!({
        "updatedAt": now,
        "rangeDays": range_days,
        "granularity": granularity,
        "codexLimits": codex_limits,
        "summary": {
            "totalCostUsd": total_cost,
            "savedCostUsd": saved_cost,
            "totalInputTokens": total_in,
            "totalOutputTokens": total_out,
            "totalCachedTokens": total_cached,
            "cacheHitRate": cache_hit_rate,
            "totalTurns": total_turns,
            "groupTurns": group_turns,
            "privateTurns": private_turns,
            "completedTurns": completed_turns,
            "failedTurns": failed_turns,
            "activeDays": active_day_set.len(),
        },
        "daily": daily,
        "models": models,
        "agents": agents_summary,
    }))
}

/// Last-resort guess used only when the runtime has never reported a context window for this
/// model. Real values come from the runtime itself (Codex `modelContextWindow`, Claude
/// `modelUsage.<model>.contextWindow`) and are persisted in `usage_records.context_window`.
pub fn estimate_context_window(provider_kind: &str, model: &str) -> i64 {
    let lower = model.to_lowercase();
    match provider_kind {
        "codex" => {
            if lower.contains("gpt-4.1") {
                1_047_576
            } else if lower.contains("o3") || lower.contains("o4") {
                200_000
            } else {
                272_000
            }
        }
        "claude" => {
            if lower.contains("1m") {
                1_000_000
            } else {
                200_000
            }
        }
        "gemini" => 1_048_576,
        "antigravity" => {
            if (lower.contains("claude")
                || lower.contains("sonnet")
                || lower.contains("opus")
                || lower.contains("haiku"))
                && !lower.contains("1m")
            {
                200_000
            } else {
                1_048_576
            }
        }
        "deepseek" => {
            if lower.contains("64k") {
                65_536
            } else {
                128_000
            }
        }
        "trae" => {
            if lower.contains("1m") || lower.contains("gemini") {
                1_000_000
            } else if lower.contains("claude")
                || lower.contains("sonnet")
                || lower.contains("opus")
                || lower.contains("haiku")
                || lower.contains("doubao")
            {
                200_000
            } else {
                128_000
            }
        }
        _ => 128_000,
    }
}

/// Most recent context window a runtime reported for this provider/model in any conversation.
fn learned_context_window(conn: &rusqlite::Connection, provider_kind: &str, model: &str) -> Option<i64> {
    if model.is_empty() {
        return None;
    }
    conn.query_row(
        "SELECT context_window FROM usage_records
         WHERE provider_kind=?1 AND model=?2 AND context_window > 0
         ORDER BY created_at DESC, rowid DESC LIMIT 1",
        params![provider_kind, model],
        |r| r.get(0),
    )
    .ok()
}

/// Window resolution order: live runtime value, then the value recorded with the usage row,
/// then one learned from an earlier turn with the same model, then the static estimate.
fn resolve_context_window(
    store: &Store,
    conn: &rusqlite::Connection,
    member: &str,
    provider_kind: &str,
    model: &str,
    reported: Option<i64>,
) -> i64 {
    if let Some(w) = reported.filter(|w| *w > 0) {
        return w;
    }
    if provider_kind == "api" {
        if let Ok(cfg) = crate::api_agent::load_config(store, member) {
            if cfg.max_context_tokens > 0 {
                return cfg.max_context_tokens;
            }
        }
    }
    learned_context_window(conn, provider_kind, model)
        .unwrap_or_else(|| estimate_context_window(provider_kind, model))
}

pub fn conversation_context(
    store: &Store,
    conversation_id: &str,
    members: &[String],
    sessions: &serde_json::Map<String, Value>,
    codex_runtime: Option<&codex::Runtime>,
) -> Result<Value, String> {
    let conn = store.connect()?;
    let mut result = serde_json::Map::new();
    for member in members {
        let provider_kind = agents::provider(store, member).unwrap_or_else(|_| member.clone());
        let session_obj = sessions.get(member);
        let session_model = session_obj
            .and_then(|s| s.get("model"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let thread_id = session_obj
            .and_then(|s| s.get("thread_id"))
            .and_then(|v| v.as_str())
            .unwrap_or("");

        let runtime_conv_id: Option<String> = conn
            .query_row(
                "SELECT runtime_conversation_id FROM agent_sessions WHERE agent_id=?1 AND conversation_id=?2",
                params![member, conversation_id],
                |r| r.get(0),
            )
            .ok();
        let alt_conv_id = runtime_conv_id.as_deref().unwrap_or(conversation_id);

        let last_compacted_at: Option<i64> = conn
            .query_row(
                "SELECT CAST(strftime('%s', last_compacted_at) AS INTEGER)
                 FROM context_governance_state
                 WHERE conversation_id=?1 AND agent_id=?2 AND last_compacted_at IS NOT NULL",
                params![conversation_id, member],
                |r| r.get(0),
            )
            .ok()
            .flatten();

        // Query latest non-zero usage record for this conversation (logical or runtime id) and agent.
        // Ignore stale usage rows recorded before the most recent context compaction/rollover.
        let latest_recorded: Option<(String, i64, i64, i64, i64)> = conn
            .query_row(
                "SELECT model, input_tokens, output_tokens, cached_tokens, context_window
                 FROM usage_records
                 WHERE (conversation_id=?1 OR conversation_id=?2) AND (agent_id=?3 OR provider_kind=?4)
                   AND (input_tokens > 0 OR output_tokens > 0 OR cached_tokens > 0)
                   AND (?5 IS NULL OR created_at > ?5)
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT 1",
                params![conversation_id, alt_conv_id, member, provider_kind, last_compacted_at],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .ok();

        let live = if provider_kind == "codex" && !thread_id.is_empty() {
            codex_runtime.and_then(|rt| rt.live_token_usage(thread_id))
        } else {
            None
        };

        let (model, input_tokens, output_tokens, cached_tokens, used_tokens, context_window, source) =
            if let Some(live) = live {
                let model = if !session_model.is_empty() {
                    session_model
                } else {
                    latest_recorded
                        .as_ref()
                        .map(|r| r.0.clone())
                        .unwrap_or_default()
                };
                let window = resolve_context_window(
                    store,
                    &conn,
                    member,
                    &provider_kind,
                    &model,
                    live.context_window,
                );
                let used = live.total_tokens.max(live.input_tokens + live.output_tokens);
                (
                    model,
                    live.input_tokens,
                    live.output_tokens,
                    live.cached_tokens,
                    used,
                    window,
                    "live",
                )
            } else if let Some((rec_model, inp, out, cached, rec_window)) = latest_recorded {
                let model = if !session_model.is_empty() {
                    session_model
                } else {
                    rec_model
                };
                let window = resolve_context_window(
                    store,
                    &conn,
                    member,
                    &provider_kind,
                    &model,
                    Some(rec_window),
                );
                // Providers like Gemini ACP, DeepSeek Harness, and Claude report cached read tokens
                // separately from non-cached inputTokens.
                let used = (effective_input_tokens(&provider_kind, inp, cached) + out).max(0);
                (model, inp, out, cached, used, window, "recorded")
            } else if let Some(rollover_tokens) =
                crate::context_governance::pending_rollover_tokens(conversation_id, member)
            {
                let window =
                    resolve_context_window(store, &conn, member, &provider_kind, &session_model, None);
                let used = rollover_tokens.max(0);
                (session_model, used, 0, 0, used, window, "recorded")
            } else {
                let window =
                    resolve_context_window(store, &conn, member, &provider_kind, &session_model, None);
                (session_model, 0, 0, 0, 0, window, "none")
            };

        let percent = if context_window > 0 && used_tokens > 0 {
            (((used_tokens as f64 / context_window as f64) * 1000.0).round() / 10.0).min(100.0)
        } else {
            0.0
        };

        result.insert(
            member.clone(),
            json!({
                "agentId": member,
                "providerKind": provider_kind,
                "model": model,
                "usedTokens": used_tokens,
                "contextWindow": context_window,
                "percent": percent,
                "inputTokens": input_tokens,
                "outputTokens": output_tokens,
                "cachedTokens": cached_tokens,
                "source": source,
            }),
        );
    }
    Ok(Value::Object(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codex_weekly_only_without_five_hour() {
        let raw = json!({
            "rateLimits": {
                "limitId": "codex",
                "primary": {
                    "usedPercent": 7,
                    "windowDurationMins": 10080,
                    "resetsAt": 1796013869
                },
                "secondary": null,
                "planType": "prolite"
            },
            "rateLimitResetCredits": {
                "availableCount": 3
            }
        });
        let parsed = parse_codex_rate_limits(&raw);
        assert_eq!(parsed["available"], true);
        assert_eq!(parsed["planType"], "prolite");
        assert_eq!(parsed["resetCreditsCount"], 3);
        let windows = parsed["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0]["kind"], "weekly");
        assert_eq!(windows[0]["remainingPercent"], 93.0);
    }

    #[test]
    fn records_and_aggregates_usage() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("test.sqlite")).unwrap();
        record(
            &store.path,
            "codex",
            "codex",
            "gpt-5.3-codex",
            "codex-personal",
            1000,
            500,
            200,
            0,
            "completed",
        );
        record(
            &store.path,
            "gemini",
            "gemini",
            "gemini-3-pro",
            "gemini-personal",
            0,
            0,
            0,
            0,
            "quota_exhausted",
        );
        let conn = store.connect().unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage_records", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn separate_cached_providers_compute_effective_input_and_cost() {
        // Gemini reports non-cached input separately from cachedReadTokens.
        assert_eq!(effective_input_tokens("gemini", 1_000_000, 9_000_000), 10_000_000);
        // Codex input_tokens already includes cached_tokens.
        assert_eq!(effective_input_tokens("codex", 10_000_000, 9_000_000), 10_000_000);
        // DeepSeek Harness reports non-cached input separately from cacheReadTokens.
        assert_eq!(effective_input_tokens("deepseek", 12_054, 5_632), 17_686);

        // Gemini Pro: 1M non-cached ($1.25) + 4M cached ($1.25) + 0.1M output ($1.00) = $3.50
        let cost = estimate_cost_usd("gemini", "gemini-4-hydrogen-medium", 1_000_000, 100_000, 4_000_000);
        assert!((cost - 3.50).abs() < 1e-6, "unexpected gemini cost: {cost}");

        // DeepSeek: 1M non-cached ($0.27) + 1M cached ($0.07) + 1M output ($1.10) = $1.44
        let ds_cost = estimate_cost_usd("deepseek", "deepseek-flash", 1_000_000, 1_000_000, 1_000_000);
        assert!((ds_cost - 1.44).abs() < 1e-6, "unexpected deepseek cost: {ds_cost}");
    }

    #[test]
    fn estimates_claude_context_window() {
        assert_eq!(estimate_context_window("claude", "opus"), 200_000);
        assert_eq!(estimate_context_window("claude", "sonnet"), 200_000);
        assert_eq!(estimate_context_window("claude", "claude-opus-4-1"), 200_000);
        assert_eq!(estimate_context_window("claude", "sonnet[1m]"), 1_000_000);
    }

    #[test]
    fn context_window_prefers_reported_then_learned_then_estimate() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("t.sqlite")).unwrap();
        let conn = store.connect().unwrap();

        // Nothing known yet: static estimate.
        assert_eq!(
            resolve_context_window(&store, &conn, "claude", "claude", "haiku", None),
            200_000
        );

        // A turn reported a 1M window for this model; other conversations learn it.
        record(&store.path, "claude", "claude", "haiku", "c1", 10, 5, 0, 1_000_000, "completed");
        assert_eq!(
            resolve_context_window(&store, &conn, "claude", "claude", "haiku", None),
            1_000_000
        );
        // A different model is unaffected.
        assert_eq!(
            resolve_context_window(&store, &conn, "claude", "claude", "opus", None),
            200_000
        );
        // An explicit reported value wins.
        assert_eq!(
            resolve_context_window(&store, &conn, "claude", "claude", "haiku", Some(500_000)),
            500_000
        );
        // Zero/unknown reported values are ignored.
        assert_eq!(
            resolve_context_window(&store, &conn, "claude", "claude", "haiku", Some(0)),
            1_000_000
        );
    }
}
