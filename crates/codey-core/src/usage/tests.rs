//! Unit tests for usage pricing, aggregation, log parsers, and rate limits.

use super::*;

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn pricing_handles_known_and_unpriced_models() {
        assert!(model_pricing("claude-sonnet-4-6").is_some());
        assert!(model_pricing("claude-opus-4-6").is_some());
        assert!(model_pricing("gpt-5.4").is_some());
        assert!(model_pricing("gpt-6-astra").is_some());
        assert!(model_pricing("gemini-2.5-pro").is_some());
        assert!(model_pricing("antigravity-model-1532").is_none());
        assert!(model_pricing("unknown").is_none());
    }

    #[test]
    fn aggregate_computes_totals_and_cache_savings() {
        let now = 1_770_000_000;
        let snap = DeviceUsageSnapshot {
            device_id: None,
            device_name: "Mac".into(),
            events: vec![
                UsageEvent {
                    timestamp: now - 1800,
                    agent: "codex".into(),
                    model: "gpt-5.4".into(),
                    session_id: "s1".into(),
                    uncached_input: 1_000_000,
                    cache_read: 4_000_000,
                    cache_write: 0,
                    output: 100_000,
                },
                UsageEvent {
                    timestamp: now - 900,
                    agent: "antigravity".into(),
                    model: "antigravity-model-1532".into(),
                    session_id: "a1".into(),
                    uncached_input: 500_000,
                    cache_read: 2_000_000,
                    cache_write: 0,
                    output: 50_000,
                },
            ],
            limits: Vec::new(),
            collected_at: now,
        };
        let agg = aggregate_usage(
            &[snap],
            None,
            &["codex".into(), "antigravity".into()],
            None,
            UsageRange::Past24h,
            now,
        );
        assert_eq!(agg.total_sessions, 2);
        assert_eq!(agg.total_tokens, 7_650_000);
        assert_eq!(agg.cached_input, 6_000_000);
        assert_eq!(agg.uncached_input, 1_500_000);
        assert_eq!(agg.output, 150_000);
        // gpt-5.4: 1M * $2.50 + 4M * $0.25 + 0.1M * $15.0 = $2.50 + $1.00 + $1.50 = $5.00
        assert!((agg.total_cost.total() - 5.0).abs() < 1e-6);
        // cache savings: 4M * ($2.50 - $0.25) = $9.00
        assert!((agg.total_cost.cache_savings - 9.0).abs() < 1e-6);
        assert_eq!(agg.providers.len(), 2);
        assert_eq!(agg.buckets.len(), 24);
        assert_eq!(agg.models.len(), 2);
    }

    #[test]
    fn parse_codex_and_claude_api_limits() {
        let claude = serde_json::json!({
            "five_hour": { "utilization": 23.0, "resets_at": "2026-12-05T06:00:00Z" },
            "seven_day": { "utilization": 77.0, "resets_at": "2026-12-10T00:00:00Z" },
            "seven_day_sonnet": { "utilization": 58.0, "resets_at": "2026-12-10T00:00:00Z" }
        });
        let cw = parse_claude_api_usage(&claude);
        assert_eq!(cw.len(), 3);
        assert_eq!(cw[0].label, "Session");
        assert!((cw[0].remaining_pct - 77.0).abs() < 1e-6);
        assert_eq!(cw[1].label, "Weekly");
        assert!((cw[1].remaining_pct - 23.0).abs() < 1e-6);
        assert_eq!(cw[2].label, "Weekly · Sonnet");
        assert!((cw[2].remaining_pct - 42.0).abs() < 1e-6);

        let codex = serde_json::json!({
            "rate_limit": {
                "secondary_window": {
                    "used_percent": 8.0,
                    "limit_window_seconds": 604800,
                    "reset_at": 1770500000
                }
            },
            "credits": { "balance": "62500.0000000000" }
        });
        let kw = parse_codex_api_usage(&codex);
        assert_eq!(kw.len(), 1);
        assert_eq!(kw[0].label, "Weekly");
        assert!((kw[0].remaining_pct - 92.0).abs() < 1e-6);
        assert_eq!(kw[0].extra.as_deref(), Some("62,500"));

        let agy = serde_json::json!({
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                { "window": "weekly", "remaining_fraction": 0.4368, "reset_time": "2026-12-09T06:57:14Z" },
                                { "window": "5h", "remaining_fraction": 0.9341, "reset_time": "2026-12-05T06:21:53Z" }
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                { "window": "weekly", "remaining_fraction": 1.0, "reset_time": "1970-01-01T00:00:00Z" }
                            ]
                        }
                    ]
                }
            }
        });
        let aw = parse_antigravity_usage_json(&agy);
        assert_eq!(aw.len(), 3);
        assert_eq!(aw[0].label, "Weekly · Gemini");
        assert!((aw[0].remaining_pct - 43.68).abs() < 1e-3);
        assert!(aw[0].resets_at.is_some());
        assert_eq!(aw[1].label, "5h · Gemini");
        assert_eq!(aw[2].label, "Weekly · Claude & GPT");
        assert!((aw[2].remaining_pct - 100.0).abs() < 1e-6);
        assert!(aw[2].resets_at.is_none());

        let grok = serde_json::json!({
            "creditUsagePercent": 1.0,
            "currentPeriod": {
                "type": "USAGE_PERIOD_TYPE_WEEKLY",
                "start": "2026-12-02T04:57:59.325+00:00",
                "end": "2026-12-09T04:57:59.325+00:00"
            },
            "prepaidBalance": { "val": 0 }
        });
        let gw = parse_grok_billing_config(&grok);
        assert_eq!(gw.len(), 1);
        assert_eq!(gw[0].label, "Weekly");
        assert!((gw[0].remaining_pct - 99.0).abs() < 1e-6);
        assert_eq!(gw[0].window_secs, Some(7 * 86400));
        assert!(gw[0].resets_at.is_some());
        assert!(gw[0].extra.is_none());
    }

    #[test]
    fn formatting_helpers_match_expected_precision() {
        assert_eq!(format_usd(0.0), "$0.00");
        assert_eq!(format_usd(90.69), "$90.69");
        assert_eq!(format_usd(1566.58), "$1,566.58");
        assert_eq!(format_tokens_compact(950), "950");
        assert_eq!(format_tokens_compact(18_400_000), "18.4M");
        assert_eq!(format_tokens_compact(443_000_000), "443M");
        assert_eq!(format_tokens_compact(2_160_000), "2.16M");
        assert_eq!(format_reset_countdown(Some(1000 + 5 * 86400 + 6 * 3600), 1000), "5d 6h");
        assert_eq!(format_reset_countdown(Some(1000), 1000), "resets now");
    }

    #[test]
    fn parsers_deduplicate_codex_claude_and_antigravity_logs() {
        let dir = std::env::temp_dir().join(format!("codey-usage-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();

        // Codex rollout JSONL with duplicate cumulative token_count frame + rate_limits
        let codex_path = dir.join("codex.jsonl");
        std::fs::write(
            &codex_path,
            concat!(
                r#"{"timestamp":"2026-12-05T01:00:00Z","type":"session_meta","payload":{"id":"codex-s1"}}"#, "\n",
                r#"{"timestamp":"2026-12-05T01:00:01Z","type":"turn_context","payload":{"model":"gpt-5.4"}}"#, "\n",
                r#"{"timestamp":"2026-12-05T01:01:00Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1000,"cached_input_tokens":400,"output_tokens":100}},"rate_limits":{"secondary":{"used_percent":12.0,"window_minutes":10080,"resets_at":1796500000}}}}"#, "\n",
                r#"{"timestamp":"2026-12-05T01:01:01Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1000,"cached_input_tokens":400,"output_tokens":100}}}}"#, "\n",
                r#"{"timestamp":"2026-12-05T01:02:00Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":2500,"cached_input_tokens":1400,"output_tokens":250}}}}"#, "\n",
            ),
        )
        .unwrap();
        let mut codex_events = Vec::new();
        let mut codex_rl = None;
        parse_codex_file(&codex_path, 0, &mut codex_events, &mut codex_rl);
        assert_eq!(codex_events.len(), 2);
        assert_eq!(codex_events[0].uncached_input, 600);
        assert_eq!(codex_events[0].cache_read, 400);
        assert_eq!(codex_events[0].output, 100);
        assert_eq!(codex_events[1].uncached_input, 500);
        assert_eq!(codex_events[1].cache_read, 1000);
        assert_eq!(codex_events[1].output, 150);
        assert!(codex_rl.is_some());

        // Claude JSONL with duplicate streaming message id
        let claude_path = dir.join("claude.jsonl");
        std::fs::write(
            &claude_path,
            concat!(
                r#"{"type":"assistant","timestamp":"2026-12-05T01:00:00Z","sessionId":"c1","requestId":"r1","message":{"id":"m1","model":"claude-sonnet-4-6","usage":{"input_tokens":20,"cache_creation_input_tokens":100,"cache_read_input_tokens":500,"output_tokens":10}}}"#, "\n",
                r#"{"type":"assistant","timestamp":"2026-12-05T01:00:02Z","sessionId":"c1","requestId":"r1","message":{"id":"m1","model":"claude-sonnet-4-6","usage":{"input_tokens":20,"cache_creation_input_tokens":100,"cache_read_input_tokens":500,"output_tokens":240}}}"#, "\n",
            ),
        )
        .unwrap();
        let mut deduped = HashMap::new();
        let mut undeduped = Vec::new();
        parse_claude_file(&claude_path, 0, &mut deduped, &mut undeduped);
        assert_eq!(deduped.len(), 1);
        let ce = deduped.values().next().unwrap();
        assert_eq!((ce.uncached_input, ce.cache_write, ce.cache_read, ce.output), (20, 100, 500, 240));

        // Antigravity transcript JSONL
        let agy_path = dir.join("transcript.jsonl");
        std::fs::write(
            &agy_path,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","created_at":"2026-12-05T01:22:00Z","model":"gemini-4-neon-high","input_tokens":4584,"cache_read_tokens":13344,"output_tokens":444}"#,
        )
        .unwrap();
        let mut agy_events = Vec::new();
        parse_antigravity_transcript(&agy_path, "conv-1", 0, &mut agy_events);
        assert_eq!(agy_events.len(), 1);
        assert_eq!((agy_events[0].uncached_input, agy_events[0].cache_read, agy_events[0].output), (4584, 13344, 444));

        // Grok Build usage.json
        let grok_path = dir.join("usage.json");
        std::fs::write(
            &grok_path,
            r#"{"sessionId":"g1","updatedAt":"2026-12-05T01:00:00Z","turns":[{"turnNumber":1,"endedAt":"2026-12-05T01:00:00Z","modelUsage":{"grok-4.7-build":{"inputTokens":150549,"outputTokens":1708,"cachedReadTokens":117504,"cacheCreationTokens":0}}}]}"#,
        )
        .unwrap();
        let mut grok_events = Vec::new();
        parse_grok_usage_file(&grok_path, 0, &mut grok_events);
        assert_eq!(grok_events.len(), 1);
        assert_eq!(grok_events[0].agent, "grok");
        assert_eq!(grok_events[0].model, "grok-4.7-build");
        assert_eq!((grok_events[0].uncached_input, grok_events[0].cache_read, grok_events[0].output), (33045, 117504, 1708));

        // Incremental file parse cache hits on unchanged file and invalidates on write
        let mut parses = 0usize;
        let (first, _) = cached_parse_file(&grok_path, 0, |p| {
            parses += 1;
            let mut evs = Vec::new();
            parse_grok_usage_file(p, 0, &mut evs);
            (evs, None)
        });
        let (second, _) = cached_parse_file(&grok_path, 0, |p| {
            parses += 1;
            let mut evs = Vec::new();
            parse_grok_usage_file(p, 0, &mut evs);
            (evs, None)
        });
        assert_eq!(parses, 1);
        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
