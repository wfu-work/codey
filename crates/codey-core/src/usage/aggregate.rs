//! Usage aggregation across providers, models, and time buckets.

use super::*;

// ---- Aggregation ------------------------------------------------------------

/// Aggregated metrics for one provider (agent).
#[derive(Clone, Debug, Default)]
pub struct ProviderSummary {
    pub agent: String,
    pub cost: CostBreakdown,
    pub uncached_input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    /// Per-bucket cost series (same length as `AggregatedUsage::buckets`).
    pub cost_series: Vec<f64>,
    /// Per-bucket processed tokens series.
    pub token_series: Vec<u64>,
}

impl ProviderSummary {
    pub fn total_tokens(&self) -> u64 {
        self.uncached_input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
            .saturating_add(self.output)
    }
}

/// One row in Breakdown by Model.
#[derive(Clone, Debug)]
pub struct ModelRow {
    pub agent: String,
    pub model: String,
    pub cost: Option<f64>,
    pub tokens: u64,
}

/// One time bucket (hour for 24h, day for 7d/30d/90d).
#[derive(Clone, Debug)]
pub struct TimeBucket {
    pub label: String,
    pub short_label: String,
    pub cost: f64,
    pub tokens: u64,
}

/// Aggregated dashboard view computed from snapshots for a filter & range.
#[derive(Clone, Debug, Default)]
pub struct AggregatedUsage {
    pub range: UsageRange,
    pub total_cost: CostBreakdown,
    pub total_sessions: usize,
    pub total_tokens: u64,
    pub cached_input: u64,
    pub uncached_input: u64,
    pub cache_write: u64,
    pub output: u64,
    pub providers: Vec<ProviderSummary>,
    pub buckets: Vec<TimeBucket>,
    pub models: Vec<ModelRow>,
}

/// Aggregate raw usage snapshots into dashboard metrics.
pub fn aggregate_usage(
    snapshots: &[DeviceUsageSnapshot],
    device_filter: Option<&str>, // None = All devices, Some("") = Local, Some(id) = Remote id
    enabled_agents: &[String],
    provider_filter: Option<&str>,
    range: UsageRange,
    now_ts: i64,
) -> AggregatedUsage {
    // Canonical base ids of enabled agents (preserve order, deduplicate).
    let mut allowed_order: Vec<String> = Vec::new();
    let mut allowed_set: HashSet<String> = HashSet::new();
    for a in enabled_agents {
        let base = canonical_agent_id(a);
        if allowed_set.insert(base.clone()) {
            allowed_order.push(base);
        }
    }

    let (bucket_starts, bucket_width) = build_buckets(range, now_ts);
    let n_buckets = bucket_starts.len();
    let window_start = bucket_starts.first().copied().unwrap_or(now_ts - 86400);
    let window_end = bucket_starts.last().copied().unwrap_or(now_ts) + bucket_width;

    let mut total_cost = CostBreakdown::default();
    let mut total_sessions_set: HashSet<(String, String, String)> = HashSet::new();
    let mut total_tokens: u64 = 0;
    let mut cached_input: u64 = 0;
    let mut uncached_input: u64 = 0;
    let mut cache_write: u64 = 0;
    let mut output: u64 = 0;

    struct ProviderAcc {
        cost: CostBreakdown,
        uncached_input: u64,
        cache_read: u64,
        cache_write: u64,
        output: u64,
        cost_series: Vec<f64>,
        token_series: Vec<u64>,
    }

    let mut by_provider: HashMap<String, ProviderAcc> = HashMap::new();
    struct ModelAcc {
        agent: String,
        model: String,
        priced: bool,
        cost: f64,
        tokens: u64,
    }
    let mut by_model: HashMap<(String, String), ModelAcc> = HashMap::new();

    let mut bucket_costs = vec![0.0f64; n_buckets];
    let mut bucket_tokens = vec![0u64; n_buckets];

    for snap in snapshots {
        if let Some(filter) = device_filter {
            let snap_key = snap.device_id.as_deref().unwrap_or("");
            if snap_key != filter {
                continue;
            }
        }
        let dev_key = snap.device_id.clone().unwrap_or_default();
        for ev in &snap.events {
            if ev.timestamp < window_start || ev.timestamp >= window_end {
                continue;
            }
            let base = canonical_agent_id(&ev.agent);
            if !allowed_set.is_empty() && !allowed_set.contains(&base) {
                continue;
            }
            if let Some(pf) = provider_filter
                && canonical_agent_id(pf) != base
            {
                continue;
            }

            let bucket_idx = ((ev.timestamp - window_start) / bucket_width)
                .clamp(0, n_buckets.saturating_sub(1) as i64) as usize;

            let ev_tokens = ev.total_tokens();
            let ev_cost = event_cost(ev);

            if let Some(c) = ev_cost {
                total_cost.add(c);
                bucket_costs[bucket_idx] += c.total();
            }
            total_tokens = total_tokens.saturating_add(ev_tokens);
            cached_input = cached_input.saturating_add(ev.cache_read);
            uncached_input = uncached_input.saturating_add(ev.uncached_input);
            cache_write = cache_write.saturating_add(ev.cache_write);
            output = output.saturating_add(ev.output);

            bucket_tokens[bucket_idx] = bucket_tokens[bucket_idx].saturating_add(ev_tokens);
            total_sessions_set.insert((dev_key.clone(), base.clone(), ev.session_id.clone()));

            let pacc = by_provider.entry(base.clone()).or_insert_with(|| ProviderAcc {
                cost: CostBreakdown::default(),
                uncached_input: 0,
                cache_read: 0,
                cache_write: 0,
                output: 0,
                cost_series: vec![0.0; n_buckets],
                token_series: vec![0; n_buckets],
            });
            if let Some(c) = ev_cost {
                pacc.cost.add(c);
                pacc.cost_series[bucket_idx] += c.total();
            }
            pacc.uncached_input = pacc.uncached_input.saturating_add(ev.uncached_input);
            pacc.cache_read = pacc.cache_read.saturating_add(ev.cache_read);
            pacc.cache_write = pacc.cache_write.saturating_add(ev.cache_write);
            pacc.output = pacc.output.saturating_add(ev.output);
            pacc.token_series[bucket_idx] = pacc.token_series[bucket_idx].saturating_add(ev_tokens);

            let macc = by_model
                .entry((base.clone(), ev.model.clone()))
                .or_insert_with(|| ModelAcc {
                    agent: base.clone(),
                    model: ev.model.clone(),
                    priced: false,
                    cost: 0.0,
                    tokens: 0,
                });
            if let Some(c) = ev_cost {
                macc.priced = true;
                macc.cost += c.total();
            }
            macc.tokens = macc.tokens.saturating_add(ev_tokens);
        }
    }

    // Build provider summaries: include every enabled agent that either has usage
    // or is explicitly selected; sort by cost desc then tokens desc.
    let mut providers: Vec<ProviderSummary> = by_provider
        .into_iter()
        .map(|(agent, acc)| ProviderSummary {
            agent,
            cost: acc.cost,
            uncached_input: acc.uncached_input,
            cache_read: acc.cache_read,
            cache_write: acc.cache_write,
            output: acc.output,
            cost_series: acc.cost_series,
            token_series: acc.token_series,
        })
        .collect();

    // Also include enabled agents with 0 usage when showing all providers (up to all enabled)
    // so the user sees every enabled agent clearly in the summary list.
    for agent in &allowed_order {
        if let Some(pf) = provider_filter
            && canonical_agent_id(pf) != *agent
        {
            continue;
        }
        if !providers.iter().any(|p| p.agent == *agent) {
            providers.push(ProviderSummary {
                agent: agent.clone(),
                cost_series: vec![0.0; n_buckets],
                token_series: vec![0; n_buckets],
                ..Default::default()
            });
        }
    }

    providers.sort_by(|a, b| {
        b.cost
            .total()
            .partial_cmp(&a.cost.total())
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.total_tokens().cmp(&a.total_tokens()))
            .then_with(|| a.agent.cmp(&b.agent))
    });

    let buckets: Vec<TimeBucket> = bucket_starts
        .into_iter()
        .enumerate()
        .map(|(i, ts)| {
            let (label, short_label) = format_bucket_label(range, ts);
            TimeBucket {
                label,
                short_label,
                cost: bucket_costs[i],
                tokens: bucket_tokens[i],
            }
        })
        .collect();

    let models: Vec<ModelRow> = by_model
        .into_values()
        .map(|m| ModelRow {
            agent: m.agent,
            model: m.model,
            cost: m.priced.then_some(m.cost),
            tokens: m.tokens,
        })
        .collect();

    AggregatedUsage {
        range,
        total_cost,
        total_sessions: total_sessions_set.len(),
        total_tokens,
        cached_input,
        uncached_input,
        cache_write,
        output,
        providers,
        buckets,
        models,
    }
}

pub(super) fn build_buckets(range: UsageRange, now_ts: i64) -> (Vec<i64>, i64) {
    let dt = Local.timestamp_opt(now_ts, 0).single().unwrap_or_else(Local::now);
    match range {
        UsageRange::Past24h => {
            // 24 one-hour buckets ending at the current local hour.
            let current_hour = dt
                .with_minute(0)
                .and_then(|d| d.with_second(0))
                .and_then(|d| d.with_nanosecond(0))
                .unwrap_or(dt)
                .timestamp();
            let starts = (0..24)
                .map(|i| current_hour - (23 - i) * 3600)
                .collect();
            (starts, 3600)
        }
        UsageRange::Days7 | UsageRange::Days30 | UsageRange::Days90 => {
            let days = range.days();
            let today_start = Local
                .with_ymd_and_hms(dt.year(), dt.month(), dt.day(), 0, 0, 0)
                .earliest()
                .unwrap_or(dt)
                .timestamp();
            let starts = (0..days)
                .map(|i| today_start - (days - 1 - i) * 86400)
                .collect();
            (starts, 86400)
        }
    }
}

pub(super) fn format_bucket_label(range: UsageRange, ts: i64) -> (String, String) {
    let dt = Local.timestamp_opt(ts, 0).single().unwrap_or_else(Local::now);
    if range.is_hourly() {
        let hour24 = dt.hour();
        let (hour12, suffix) = match hour24 {
            0 => (12, "AM"),
            1..=11 => (hour24, "AM"),
            12 => (12, "PM"),
            _ => (hour24 - 12, "PM"),
        };
        let short = format!("{hour12} {suffix}");
        let full = format!("{}, {hour12}:00 {suffix}", dt.format("%b %-d"));
        (full, short)
    } else {
        let short = dt.format("%b %-d").to_string();
        let full = dt.format("%b %-d, %Y").to_string();
        (full, short)
    }
}

pub fn canonical_agent_id(agent: &str) -> String {
    crate::agl_bridge::agent_base(agent).to_ascii_lowercase()
}

