use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::thread;

use chrono::{DateTime, Duration, TimeZone, Utc};
use pica_types::{
    AppConfig, GroupMember, ModelInfo, ProviderConfig, ProviderKeyEntry, ProviderKind, ProxyMode,
    QuotaSignal, RoutingGroup, RoutingStrategy, StickyMode, WireProtocol,
};
use pica_router::{
    compute_session_fingerprint, compute_stable_session_fingerprint, is_key_level_cooldown_status,
    is_transient_failure, pace_score, parse_ratelimit_headers, parse_retry_after_secs,
    should_failover, smart_score, vendor_cache_ttl_secs, vendor_cache_ttl_secs_for_model,
    HealthTracker, ModelTarget, QuotaTracker, RouterEngine, RouterError, StickyCache,
    StickySnapshotEntry, AUTO_SHORT_STICKY_TTL_SECS, BASE_COOLDOWN_SECS, MAX_COOLDOWN_SECS,
    MAX_STICKY_ENTRIES, MAX_TRACKED_ENTRIES, RPM_WINDOW_SECS, VENDOR_LONG_CACHE_TTL_SECS,
};

fn base_time() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 28, 12, 0, 0)
        .single()
        .expect("valid timestamp")
}

fn make_provider(id: &str, model_ids: &[&str], key_refs: &[&str], enabled: bool) -> ProviderConfig {
    ProviderConfig {
        id: id.to_string(),
        name: id.to_string(),
        kind: ProviderKind::ApiKey,
        protocol: WireProtocol::OpenAiChat,
        base_url: format!("https://{id}.example.test/v1"),
        models: model_ids
            .iter()
            .map(|m| ModelInfo {
                id: (*m).to_string(),
                display_name: (*m).to_string(),
                context_window: 128_000,
                max_output_tokens: 8_192,
                input_price_per_m: 1.0,
                output_price_per_m: 2.0,
                cached_input_price_per_m: 0.5,
                cache_write_price_per_m: 0.0,
                supports_vision: false,
                supports_reasoning: false,
                supports_tools: true,
                reasoning_levels: Vec::new(),
                enabled: true,
                upstream_id: None,
                user_modified: false,
            })
            .collect(),
        key_refs: key_refs.iter().map(|k| (*k).to_string()).collect(),
        keys: Vec::new(),
        enabled,
        proxy: None,
        proxy_mode: ProxyMode::Inherit,
        key_strategy: RoutingStrategy::Order,
        timeout_secs: None,
        icon_url: None,
        extra_headers: BTreeMap::new(),
        extra_query_params: BTreeMap::new(),
        skip_redaction: None,
    }
}

fn make_member(provider_id: &str, model_id: &str, key_ref: Option<&str>) -> GroupMember {
    GroupMember {
        provider_id: provider_id.to_string(),
        model_id: model_id.to_string(),
        key_ref: key_ref.map(str::to_string),
        weight: 1,
        enabled: true,
        max_rpm: None,
        target_group: None,
    }
}

fn make_group(
    id: &str,
    strategy: RoutingStrategy,
    sticky_ttl_secs: u64,
    members: Vec<GroupMember>,
) -> RoutingGroup {
    RoutingGroup {
        id: id.to_string(),
        name: id.to_string(),
        strategy,
        sticky_ttl_secs,
        members,
        enabled: true,
        ..RoutingGroup::default()
    }
}

fn make_signal(
    member_key: &str,
    window: &str,
    remaining_pct: f64,
    resets_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
) -> QuotaSignal {
    QuotaSignal {
        member_key: member_key.to_string(),
        window_name: window.to_string(),
        remaining_pct,
        resets_at,
        remaining_usd: None,
        updated_at,
    }
}

fn sample_config() -> AppConfig {
    let mut cfg = AppConfig::default();
    cfg.upsert_provider(make_provider("openai", &["gpt-4o"], &["key:oai"], true));
    cfg.upsert_provider(make_provider(
        "anthropic",
        &["claude-sonnet"],
        &["key:a1", "key:a2"],
        true,
    ));
    cfg.upsert_provider(make_provider(
        "openrouter",
        &["anthropic/claude-3.7-sonnet"],
        &["key:or"],
        true,
    ));
    cfg.upsert_group(make_group(
        "coding",
        RoutingStrategy::Order,
        300,
        vec![
            make_member("anthropic", "claude-sonnet", Some("key:a1")),
            make_member("anthropic", "claude-sonnet", Some("key:a2")),
            make_member("openai", "gpt-4o", Some("key:oai")),
        ],
    ));
    cfg.default_group = Some("coding".to_string());
    cfg
}

#[test]
fn target_parsing_covers_groups_prefixes_nested_slashes_and_bare_models() {
    let cfg = sample_config();

    assert_eq!(
        ModelTarget::parse("group/coding", &cfg).expect("group prefix"),
        ModelTarget::Group {
            group_id: "coding".into()
        }
    );
    assert_eq!(
        ModelTarget::parse("coding", &cfg).expect("bare group id"),
        ModelTarget::Group {
            group_id: "coding".into()
        }
    );
    assert_eq!(
        ModelTarget::parse("pica/openai/gpt-4o", &cfg).expect("pica prefix"),
        ModelTarget::Direct {
            provider_id: "openai".into(),
            model_id: "gpt-4o".into()
        }
    );
    assert_eq!(
        ModelTarget::parse("openrouter/anthropic/claude-3.7-sonnet", &cfg)
            .expect("nested slash preserved"),
        ModelTarget::Direct {
            provider_id: "openrouter".into(),
            model_id: "anthropic/claude-3.7-sonnet".into()
        }
    );
    assert_eq!(
        ModelTarget::parse("pica/openrouter/anthropic/claude-3.7-sonnet", &cfg)
            .expect("pica nested slash preserved"),
        ModelTarget::Direct {
            provider_id: "openrouter".into(),
            model_id: "anthropic/claude-3.7-sonnet".into()
        }
    );
    assert_eq!(
        ModelTarget::parse("gpt-4o", &cfg).expect("bare model owning provider"),
        ModelTarget::Direct {
            provider_id: "openai".into(),
            model_id: "gpt-4o".into()
        }
    );
    assert_eq!(
        ModelTarget::parse("unknown-model", &cfg).expect("fallback to default_group"),
        ModelTarget::Group {
            group_id: "coding".into()
        }
    );

    assert!(matches!(
        ModelTarget::parse("   ", &cfg),
        Err(RouterError::EmptyModel)
    ));
    assert!(matches!(
        ModelTarget::parse("group/", &cfg),
        Err(RouterError::InvalidTarget(_))
    ));
    assert!(matches!(
        ModelTarget::parse("pica/openai", &cfg),
        Err(RouterError::InvalidTarget(_))
    ));
    assert!(matches!(
        ModelTarget::parse("pica//gpt-4o", &cfg),
        Err(RouterError::InvalidTarget(_))
    ));

    let mut no_default = cfg.clone();
    no_default.default_group = None;
    assert!(matches!(
        ModelTarget::parse("unknown-model", &no_default),
        Err(RouterError::TargetNotFound(_))
    ));
}

#[test]
fn disabled_group_fails_closed_even_if_provider_shares_model_name() {
    let mut cfg = AppConfig::default();
    cfg.upsert_provider(make_provider("openai", &["shared"], &["k1"], true));
    let mut g = make_group("shared", RoutingStrategy::Order, 0, vec![]);
    g.enabled = false;
    cfg.upsert_group(g);

    let engine = RouterEngine::new();
    let err = engine.plan_route(&cfg, "shared", None, base_time());
    assert!(matches!(err, Err(RouterError::GroupNotFound(id)) if id == "shared"));
}

#[test]
fn order_strategy_fails_over_and_tries_earliest_recovering_when_all_cooling() {
    let cfg = sample_config();
    let engine = RouterEngine::new();
    let t0 = base_time();

    let plan = engine.plan_route(&cfg, "coding", None, t0).expect("plan");
    let keys: Vec<_> = plan.iter().map(|c| c.member_key.as_str()).collect();
    assert_eq!(
        keys,
        vec![
            "anthropic:claude-sonnet:key:a1",
            "anthropic:claude-sonnet:key:a2",
            "openai:gpt-4o:key:oai",
        ]
    );

    // Fail first member at t0 (15s cooldown -> recovers at t0+15s).
    engine.record_failure(&plan[0], Some(429), None, t0);
    let plan2 = engine
        .plan_route(&cfg, "coding", None, t0 + Duration::seconds(1))
        .expect("plan2");
    assert_eq!(plan2[0].member_key, "anthropic:claude-sonnet:key:a2");
    assert_eq!(plan2[1].member_key, "openai:gpt-4o:key:oai");
    assert_eq!(plan2[2].member_key, "anthropic:claude-sonnet:key:a1");
    assert!(plan2[2].reason.contains("cooldown"));

    // Fail second member with Retry-After 120s, third with 60s -> all cooling down.
    engine.record_failure(&plan[1], Some(429), Some(120), t0 + Duration::seconds(1));
    engine.record_failure(&plan[2], None, Some(60), t0 + Duration::seconds(1));

    let all_cooling = engine
        .plan_route(&cfg, "coding", None, t0 + Duration::seconds(2))
        .expect("last resort plan");
    assert_eq!(all_cooling[0].member_key, "anthropic:claude-sonnet:key:a1");
    assert_eq!(all_cooling[1].member_key, "openai:gpt-4o:key:oai");
    assert_eq!(all_cooling[2].member_key, "anthropic:claude-sonnet:key:a2");
}

#[test]
fn rotate_strategy_cycles_round_robin_across_healthy_members() {
    let mut cfg = sample_config();
    cfg.find_group_mut("coding").expect("group").strategy = RoutingStrategy::Rotate;
    let engine = RouterEngine::new();
    let t0 = base_time();

    let mut primaries = Vec::new();
    for _ in 0..4 {
        let plan = engine.plan_route(&cfg, "coding", None, t0).expect("plan");
        primaries.push(plan[0].member_key.clone());
    }
    assert_eq!(
        primaries,
        vec![
            "anthropic:claude-sonnet:key:a1",
            "anthropic:claude-sonnet:key:a2",
            "openai:gpt-4o:key:oai",
            "anthropic:claude-sonnet:key:a1",
        ]
    );
}

#[test]
fn usage_strategy_picks_least_used_member_first() {
    let mut cfg = sample_config();
    cfg.find_group_mut("coding").expect("group").strategy = RoutingStrategy::Usage;
    let engine = RouterEngine::new();
    let t0 = base_time();

    let plan = engine.plan_route(&cfg, "coding", None, t0).expect("plan");
    engine.record_success(&plan[0], None, None, 1_500, t0);
    engine.record_success(&plan[1], None, None, 400, t0);
    engine.record_success(&plan[2], None, None, 2_000, t0);

    let ordered = engine.plan_route(&cfg, "coding", None, t0).expect("ordered");
    let keys: Vec<_> = ordered.iter().map(|c| c.member_key.as_str()).collect();
    assert_eq!(
        keys,
        vec![
            "anthropic:claude-sonnet:key:a2", // 400 tok
            "anthropic:claude-sonnet:key:a1", // 1500 tok
            "openai:gpt-4o:key:oai",          // 2000 tok
        ]
    );
}

#[test]
fn smart_strategy_prefers_fastest_reset_skips_exhausted_and_falls_back_to_plain_key() {
    let mut cfg = sample_config();
    cfg.find_group_mut("coding").expect("group").strategy = RoutingStrategy::Smart;
    let engine = RouterEngine::new();
    let t0 = base_time();

    let a1 = "anthropic:claude-sonnet:key:a1";
    let a2 = "anthropic:claude-sonnet:key:a2";
    let oai = "openai:gpt-4o:key:oai";

    // a1 is exhausted (0.5%, resets soonest), a2 has quota resetting in 3h, oai is plain API key.
    engine.ingest_quotas(vec![
        make_signal(a1, "5h", 0.5, Some(t0 + Duration::minutes(20)), t0),
        make_signal(a2, "5h", 35.0, Some(t0 + Duration::hours(3)), t0),
    ]);

    let mixed_plan = engine.plan_route(&cfg, "coding", None, t0).expect("mixed");
    assert_eq!(
        mixed_plan
            .iter()
            .map(|c| c.member_key.as_str())
            .collect::<Vec<_>>(),
        vec![a2, oai, a1]
    );

    // Now give oai a healthy quota resetting in 45m -> oai beats a2 (3h); a1 stays last (exhausted).
    engine.ingest_quota(make_signal(oai, "5h", 20.0, Some(t0 + Duration::minutes(45)), t0));
    let plan2 = engine.plan_route(&cfg, "coding", None, t0).expect("plan2");
    assert_eq!(
        plan2.iter().map(|c| c.member_key.as_str()).collect::<Vec<_>>(),
        vec![oai, a2, a1]
    );

    // Pure smart_score check: exhausted <= 1.0 returns Some(0.0); sooner reset strictly higher.
    let exhausted_score = smart_score(
        &[make_signal(a1, "5h", 1.0, Some(t0 + Duration::minutes(10)), t0)],
        t0,
    );
    let soon_score = smart_score(
        &[make_signal(oai, "5h", 10.0, Some(t0 + Duration::hours(1)), t0)],
        t0,
    );
    let later_score = smart_score(
        &[make_signal(a2, "5h", 80.0, Some(t0 + Duration::hours(4)), t0)],
        t0,
    );
    assert_eq!(exhausted_score, Some(0.0));
    assert!(soon_score > later_score);
    assert!(later_score > exhausted_score);
    assert_eq!(smart_score(&[], t0), None);
}

#[test]
fn pace_strategy_prefers_highest_remaining_pct_per_hour_and_respects_floor_and_multi_window() {
    let mut cfg = sample_config();
    cfg.find_group_mut("coding").expect("group").strategy = RoutingStrategy::Pace;
    let engine = RouterEngine::new();
    let t0 = base_time();

    let a1 = "anthropic:claude-sonnet:key:a1";
    let a2 = "anthropic:claude-sonnet:key:a2";
    let oai = "openai:gpt-4o:key:oai";

    // a1: 20% / 4h = 5%/h
    // a2: 60% / 2h = 30%/h
    // oai: 50% / 5h = 10%/h
    engine.ingest_quotas(vec![
        make_signal(a1, "5h", 20.0, Some(t0 + Duration::hours(4)), t0),
        make_signal(a2, "5h", 60.0, Some(t0 + Duration::hours(2)), t0),
        make_signal(oai, "5h", 50.0, Some(t0 + Duration::hours(5)), t0),
    ]);

    let plan = engine.plan_route(&cfg, "coding", None, t0).expect("plan");
    assert_eq!(
        plan.iter().map(|c| c.member_key.as_str()).collect::<Vec<_>>(),
        vec![a2, oai, a1]
    );

    // Multi-window constraint: if a2's 7d window drops to 10% over 100h (0.1%/h), it drops behind both.
    engine.ingest_quota(make_signal(
        a2,
        "7d",
        10.0,
        Some(t0 + Duration::hours(100)),
        t0 + Duration::seconds(1),
    ));
    let constrained = engine
        .plan_route(&cfg, "coding", None, t0 + Duration::seconds(1))
        .expect("constrained");
    assert_eq!(
        constrained
            .iter()
            .map(|c| c.member_key.as_str())
            .collect::<Vec<_>>(),
        vec![oai, a1, a2]
    );

    // Verify 0.25h floor: 50% left with 5 minutes until reset => 50 / 0.25 = 200.0.
    let floored = pace_score(
        &[make_signal(a1, "5h", 50.0, Some(t0 + Duration::minutes(5)), t0)],
        t0,
    )
    .expect("floored score");
    assert!((floored - 200.0).abs() < 1e-6);

    // Exhausted 7d window blocks even if 5h window looks plentiful.
    let multi_exhausted = pace_score(
        &[
            make_signal(a1, "5h", 90.0, Some(t0 + Duration::hours(1)), t0),
            make_signal(a1, "7d", 0.5, Some(t0 + Duration::hours(48)), t0),
        ],
        t0,
    );
    assert_eq!(multi_exhausted, Some(0.0));
}

#[test]
fn sticky_session_persists_in_ttl_breaks_on_cooldown_or_exhaustion_and_expires() {
    let mut cfg = sample_config();
    cfg.find_group_mut("coding").expect("group").strategy = RoutingStrategy::Rotate;
    let group = cfg.find_group("coding").expect("group").clone();
    let engine = RouterEngine::new();
    let t0 = base_time();

    let fp1 = compute_session_fingerprint("client-1", "coding", "system prompt prefix A");
    let fp2 = compute_session_fingerprint("client-1", "coding", "system prompt prefix B");
    assert_ne!(fp1, fp2);
    assert_eq!(fp1.len(), 64);
    assert!(!fp1.contains("system prompt"));

    // First turn chooses a1 and pins it.
    let p1 = engine.plan_route(&cfg, "coding", Some(&fp1), t0).expect("p1");
    assert_eq!(p1[0].member_key, "anthropic:claude-sonnet:key:a1");
    engine.record_success(&p1[0], Some(&group), Some(&fp1), 100, t0);

    // Within TTL, stays pinned to a1 despite Rotate strategy.
    let p2 = engine
        .plan_route(&cfg, "coding", Some(&fp1), t0 + Duration::seconds(100))
        .expect("p2");
    assert_eq!(p2[0].member_key, "anthropic:claude-sonnet:key:a1");
    assert!(p2[0].reason.contains("sticky"));
    assert!(engine.recent_decisions(1)[0].sticky_hit);

    // After TTL expires, rotates to next member.
    let p3 = engine
        .plan_route(&cfg, "coding", Some(&fp1), t0 + Duration::seconds(301))
        .expect("p3");
    assert_ne!(p3[0].member_key, "anthropic:claude-sonnet:key:a1");
    assert!(!engine.recent_decisions(1)[0].sticky_hit);

    // Re-pin to chosen member, then trigger cooldown -> stickiness breaks immediately.
    let pinned_key = p3[0].member_key.clone();
    engine.record_success(&p3[0], Some(&group), Some(&fp1), 100, t0 + Duration::seconds(301));
    engine.record_failure(&p3[0], Some(503), None, t0 + Duration::seconds(302));
    let p4 = engine
        .plan_route(&cfg, "coding", Some(&fp1), t0 + Duration::seconds(303))
        .expect("p4");
    assert_ne!(p4[0].member_key, pinned_key);
    assert!(!engine.recent_decisions(1)[0].sticky_hit);

    // Re-pin to p4[0], then exhaust quota -> stickiness breaks immediately.
    let pinned_key2 = p4[0].member_key.clone();
    engine.record_success(&p4[0], Some(&group), Some(&fp1), 100, t0 + Duration::seconds(304));
    engine.ingest_quota(make_signal(
        &pinned_key2,
        "5h",
        0.0,
        Some(t0 + Duration::hours(1)),
        t0 + Duration::seconds(305),
    ));
    let p5 = engine
        .plan_route(&cfg, "coding", Some(&fp1), t0 + Duration::seconds(306))
        .expect("p5");
    assert_ne!(p5[0].member_key, pinned_key2);
    assert!(!engine.recent_decisions(1)[0].sticky_hit);
}

#[test]
fn health_backoff_progression_retry_after_and_success_reset() {
    let mut tracker = HealthTracker::new();
    let t0 = base_time();
    let m = "openai:gpt-4o:key:1";

    assert!(is_transient_failure(None));
    assert!(is_transient_failure(Some(429)));
    assert!(is_transient_failure(Some(502)));
    assert!(is_transient_failure(Some(408)));
    assert!(!is_transient_failure(Some(400)));

    // 400 client error must NOT trigger cooldown.
    tracker.record_failure(m, Some(400), None, t0);
    assert!(!tracker.is_cooling_down(m, t0));

    let expected_secs = [BASE_COOLDOWN_SECS, 30, 60, 120, 240, MAX_COOLDOWN_SECS, MAX_COOLDOWN_SECS];
    for secs in expected_secs {
        tracker.record_failure(m, Some(429), None, t0);
        assert_eq!(
            tracker.cooldown_until(m, t0),
            Some(t0 + Duration::seconds(secs as i64))
        );
    }

    // Explicit Retry-After overrides backoff.
    tracker.record_failure(m, Some(429), Some(45), t0);
    assert_eq!(tracker.cooldown_until(m, t0), Some(t0 + Duration::seconds(45)));

    // Success clears cooldown and failure streak immediately.
    tracker.record_success(m, 250, t0 + Duration::seconds(1));
    assert!(!tracker.is_cooling_down(m, t0 + Duration::seconds(1)));
    assert_eq!(tracker.usage(m), (1, 250));

    // Next transient failure starts back at 15s.
    tracker.record_failure(m, Some(500), None, t0 + Duration::seconds(2));
    assert_eq!(
        tracker.cooldown_until(m, t0 + Duration::seconds(2)),
        Some(t0 + Duration::seconds(2 + BASE_COOLDOWN_SECS as i64))
    );
}

#[test]
fn header_parsing_handles_openai_anthropic_and_retry_after_headers() {
    let t0 = base_time();
    let reset_epoch = (t0 + Duration::hours(2)).timestamp();
    let headers = vec![
        ("X-RateLimit-Remaining-Requests".into(), "25".into()),
        ("x-ratelimit-limit-requests".into(), "100".into()),
        ("x-ratelimit-reset-requests".into(), "6m0s".into()),
        ("x-ratelimit-remaining-tokens".into(), "50000".into()),
        ("x-ratelimit-limit-tokens".into(), "200000".into()),
        ("x-ratelimit-reset-tokens".into(), "1h30s".into()),
        ("anthropic-ratelimit-unified-5h-utilization".into(), "0.72".into()),
        ("anthropic-ratelimit-unified-5h-reset".into(), reset_epoch.to_string()),
        ("anthropic-ratelimit-unified-7d-utilization".into(), "0.10".into()),
        ("Retry-After".into(), "42".into()),
    ];

    let signals = parse_ratelimit_headers("anthropic:claude-sonnet:k1", &headers, t0);
    let by_window: BTreeMap<_, _> = signals
        .into_iter()
        .map(|s| (s.window_name.clone(), s))
        .collect();

    let req = by_window.get("requests").expect("requests");
    assert!((req.remaining_pct - 25.0).abs() < 1e-6);
    assert_eq!(req.resets_at, Some(t0 + Duration::minutes(6)));

    let tok = by_window.get("tokens").expect("tokens");
    assert!((tok.remaining_pct - 25.0).abs() < 1e-6);
    assert_eq!(tok.resets_at, Some(t0 + Duration::seconds(3630)));

    let w5 = by_window.get("5h").expect("5h");
    assert!((w5.remaining_pct - 28.0).abs() < 1e-6);
    assert_eq!(w5.resets_at, Some(t0 + Duration::hours(2)));

    let w7 = by_window.get("7d").expect("7d");
    assert!((w7.remaining_pct - 90.0).abs() < 1e-6);
    assert_eq!(w7.resets_at, None);

    let ra = by_window.get("retry_after").expect("retry_after");
    assert_eq!(ra.remaining_pct, 0.0);
    assert_eq!(ra.resets_at, Some(t0 + Duration::seconds(42)));

    // Older out-of-order quota signals must not overwrite newer ones.
    let mut qt = QuotaTracker::new();
    qt.ingest(w5.clone());
    qt.ingest(make_signal(
        "anthropic:claude-sonnet:k1",
        "5h",
        99.0,
        Some(t0 + Duration::hours(2)),
        t0 - Duration::seconds(10),
    ));
    let stored = qt.active_signals_for("anthropic:claude-sonnet:k1", t0);
    assert!((stored[0].remaining_pct - 28.0).abs() < 1e-6);
}

#[test]
fn decision_history_is_bounded_and_engine_is_thread_safe() {
    let cfg = Arc::new(sample_config());
    let engine = Arc::new(RouterEngine::with_decision_capacity(5));
    let t0 = base_time();

    let handles: Vec<_> = (0..4)
        .map(|i| {
            let cfg = Arc::clone(&cfg);
            let engine = Arc::clone(&engine);
            thread::spawn(move || {
                for j in 0..10 {
                    let plan = engine
                        .plan_route(&cfg, "coding", None, t0 + Duration::seconds(i * 10 + j))
                        .expect("plan");
                    engine.record_success(&plan[0], None, None, 10, t0);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().expect("join");
    }

    assert_eq!(engine.recent_decisions(100).len(), 5);
    assert_eq!(engine.recent_decisions(2).len(), 2);
    assert_eq!(engine.recent_decisions(0).len(), 0);
    assert!(!engine.snapshot_health().is_empty());

    // Direct target multi-key failover test.
    let direct = engine
        .plan_route(&cfg, "anthropic/claude-sonnet", None, t0)
        .expect("direct");
    assert_eq!(direct.len(), 2);
    engine.record_failure(&direct[0], Some(500), None, t0);
    let direct2 = engine
        .plan_route(&cfg, "anthropic/claude-sonnet", None, t0 + Duration::seconds(1))
        .expect("direct2");
    assert_eq!(direct2[0].key_ref.as_deref(), Some("key:a2"));
}

#[test]
fn sticky_cache_collision_safety_and_ttl_zero_removal() {
    let t0 = base_time();
    assert_ne!(
        compute_session_fingerprint("ab", "c", "d"),
        compute_session_fingerprint("a", "bc", "d")
    );

    let mut cache = StickyCache::new();
    cache.put("g1", "fp", "m1", 60, t0);
    assert_eq!(cache.get("g1", "fp", t0).as_deref(), Some("m1"));
    cache.put("g1", "fp", "m2", 0, t0);
    assert_eq!(cache.get("g1", "fp", t0), None);
    assert!(cache.is_empty());
}

#[test]
fn weighted_strategy_distributes_traffic_proportionally() {
    let mut cfg = sample_config();
    let mut g = make_group(
        "weighted_pool",
        RoutingStrategy::Weighted,
        300,
        vec![
            GroupMember {
                weight: 3,
                ..make_member("anthropic", "claude-sonnet", Some("key:a1"))
            },
            GroupMember {
                weight: 1,
                ..make_member("openai", "gpt-4o", Some("key:oai"))
            },
        ],
    );
    g.sticky_ttl_secs = 0;
    cfg.upsert_group(g);

    let engine = RouterEngine::new();
    let t0 = base_time();
    let mut picks = Vec::new();
    for _ in 0..8 {
        let plan = engine.plan_route(&cfg, "weighted_pool", None, t0).expect("plan");
        assert!(plan[0].reason.contains("weighted"), "reason: {}", plan[0].reason);
        picks.push(plan[0].member_key.clone());
    }
    let a_count = picks
        .iter()
        .filter(|k| k.as_str() == "anthropic:claude-sonnet:key:a1")
        .count();
    let b_count = picks
        .iter()
        .filter(|k| k.as_str() == "openai:gpt-4o:key:oai")
        .count();
    assert_eq!(a_count, 6, "expected 3:1 weighting over 8 calls, picks={picks:?}");
    assert_eq!(b_count, 2, "expected 3:1 weighting over 8 calls, picks={picks:?}");
    // Exact 4-call periodicity: 3 vs 1.
    assert_eq!(
        picks[0..4]
            .iter()
            .filter(|k| k.as_str() == "anthropic:claude-sonnet:key:a1")
            .count(),
        3
    );

    // Direct provider multi-key weighted strategy also distributes 3:1.
    let mut direct_prov = make_provider("multi", &["m"], &[], true);
    direct_prov.key_strategy = RoutingStrategy::Weighted;
    direct_prov.keys = vec![
        ProviderKeyEntry {
            key_ref: "k_big".into(),
            weight: 3,
            ..ProviderKeyEntry::default()
        },
        ProviderKeyEntry {
            key_ref: "k_small".into(),
            weight: 1,
            ..ProviderKeyEntry::default()
        },
    ];
    direct_prov.sync_key_refs();
    let mut direct_cfg = AppConfig::default();
    direct_cfg.upsert_provider(direct_prov);
    let direct_engine = RouterEngine::new();
    let mut direct_picks = Vec::new();
    for _ in 0..4 {
        let plan = direct_engine
            .plan_route(&direct_cfg, "multi/m", None, t0)
            .expect("direct weighted");
        direct_picks.push(plan[0].key_ref.clone().unwrap_or_default());
    }
    assert_eq!(
        direct_picks
            .iter()
            .filter(|k| k.as_str() == "k_big")
            .count(),
        3
    );
    assert_eq!(
        direct_picks
            .iter()
            .filter(|k| k.as_str() == "k_small")
            .count(),
        1
    );
}

#[test]
fn sticky_mode_off_auto_and_on_behavior() {
    let mut cfg = sample_config();
    let mut group = make_group(
        "sticky_test",
        RoutingStrategy::Rotate,
        300,
        vec![
            make_member("anthropic", "claude-sonnet", Some("key:a1")),
            make_member("anthropic", "claude-sonnet", Some("key:a2")),
            make_member("openai", "gpt-4o", Some("key:oai")),
        ],
    );
    group.sticky_mode = StickyMode::Off;
    cfg.upsert_group(group.clone());

    let engine = RouterEngine::new();
    let t0 = base_time();
    let fp = compute_session_fingerprint("client", "sticky_test", "turn-1 prefix");

    // With StickyMode::Off, sticky cache is never written or read.
    let p1 = engine.plan_route(&cfg, "sticky_test", Some(&fp), t0).expect("p1");
    let first_key = p1[0].member_key.clone();
    engine.record_success(&p1[0], Some(&group), Some(&fp), 100, t0);

    let p2 = engine
        .plan_route(&cfg, "sticky_test", Some(&fp), t0 + Duration::seconds(10))
        .expect("p2");
    assert_ne!(
        p2[0].member_key, first_key,
        "StickyMode::Off must rotate rather than stick"
    );
    assert!(!engine.recent_decisions(1)[0].sticky_hit);

    // Switch to StickyMode::On: now sticks across turns within TTL.
    group.sticky_mode = StickyMode::On;
    cfg.upsert_group(group.clone());
    let pinned = p2[0].member_key.clone();
    engine.record_success(&p2[0], Some(&group), Some(&fp), 100, t0 + Duration::seconds(10));
    let p3 = engine
        .plan_route(&cfg, "sticky_test", Some(&fp), t0 + Duration::seconds(50))
        .expect("p3");
    assert_eq!(p3[0].member_key, pinned);
    assert!(p3[0].reason.contains("sticky"));
    assert!(engine.recent_decisions(1)[0].sticky_hit);

    // Quota reserve threshold break: pinned key drops to 8% <= quota_reserve_pct 10% -> sticky breaks.
    group.quota_reserve_pct = 10.0;
    cfg.upsert_group(group.clone());
    engine.ingest_quota(make_signal(
        &pinned,
        "5h",
        8.0,
        Some(t0 + Duration::hours(1)),
        t0 + Duration::seconds(51),
    ));
    let p4 = engine
        .plan_route(&cfg, "sticky_test", Some(&fp), t0 + Duration::seconds(52))
        .expect("p4");
    assert_ne!(
        p4[0].member_key, pinned,
        "pinned member in quota reserve must lose sticky affinity"
    );
    assert!(!engine.recent_decisions(1)[0].sticky_hit);
}

#[test]
fn quota_reserve_pct_deprioritizes_near_limit_members() {
    let mut cfg = sample_config();
    let mut g = make_group(
        "reserve_pool",
        RoutingStrategy::Smart,
        300,
        vec![
            make_member("anthropic", "claude-sonnet", Some("key:a1")),
            make_member("anthropic", "claude-sonnet", Some("key:a2")),
            make_member("openai", "gpt-4o", Some("key:oai")),
        ],
    );
    g.quota_reserve_pct = 10.0;
    cfg.upsert_group(g);

    let engine = RouterEngine::new();
    let t0 = base_time();
    let a1 = "anthropic:claude-sonnet:key:a1";
    let a2 = "anthropic:claude-sonnet:key:a2";
    let oai = "openai:gpt-4o:key:oai";

    // a1 has 8% left (smart score high because resets soon) but <= 10% reserve -> deprioritized!
    // a2 has 40% left resets in 4h -> primary scored.
    // oai has no quota signal -> primary unmonitored (comes after primary scored, before reserve).
    engine.ingest_quotas(vec![
        make_signal(a1, "5h", 8.0, Some(t0 + Duration::minutes(20)), t0),
        make_signal(a2, "5h", 40.0, Some(t0 + Duration::hours(4)), t0),
    ]);

    let plan = engine.plan_route(&cfg, "reserve_pool", None, t0).expect("plan");
    assert_eq!(
        plan.iter().map(|c| c.member_key.as_str()).collect::<Vec<_>>(),
        vec![a2, oai, a1]
    );
    assert!(
        plan[2].reason.contains("reserve"),
        "expected reserve reason, got: {}",
        plan[2].reason
    );

    // Same reserve tiering applies to Order strategy when quota signals are present.
    cfg.find_group_mut("reserve_pool").expect("group").strategy = RoutingStrategy::Order;
    let engine2 = RouterEngine::new();
    engine2.ingest_quotas(vec![
        make_signal(a1, "5h", 8.0, Some(t0 + Duration::minutes(20)), t0),
        make_signal(a2, "5h", 40.0, Some(t0 + Duration::hours(4)), t0),
    ]);
    let order_plan = engine2.plan_route(&cfg, "reserve_pool", None, t0).expect("order plan");
    assert_eq!(
        order_plan
            .iter()
            .map(|c| c.member_key.as_str())
            .collect::<Vec<_>>(),
        vec![a2, oai, a1]
    );
}

#[test]
fn max_rpm_sliding_window_throttles_candidates() {
    let mut cfg = AppConfig::default();
    let mut prov_a = make_provider("pa", &["m1", "m2"], &[], true);
    prov_a.keys = vec![
        ProviderKeyEntry {
            key_ref: "k1".into(),
            max_rpm: Some(1),
            ..ProviderKeyEntry::default()
        },
        ProviderKeyEntry {
            key_ref: "k2".into(),
            ..ProviderKeyEntry::default()
        },
    ];
    prov_a.sync_key_refs();
    let mut prov_b = make_provider("pb", &["m1"], &["kb"], true);
    prov_b.keys = vec![ProviderKeyEntry {
        key_ref: "kb".into(),
        ..ProviderKeyEntry::default()
    }];
    prov_b.sync_key_refs();
    cfg.upsert_provider(prov_a);
    cfg.upsert_provider(prov_b);

    let g = make_group(
        "rpm_group",
        RoutingStrategy::Order,
        0,
        vec![
            GroupMember {
                max_rpm: Some(2),
                ..make_member("pa", "m1", Some("k1"))
            },
            make_member("pb", "m1", Some("kb")),
        ],
    );
    cfg.upsert_group(g);

    let engine = RouterEngine::new();
    let t0 = base_time();
    let p1 = engine.plan_route(&cfg, "rpm_group", None, t0).expect("p1");
    assert_eq!(p1[0].member_key, "pa:m1:k1");

    // Record 1 dispatch-time request on pa:m1:k1 -> hits both member max_rpm (1/2) and key max_rpm (1/1).
    engine.record_request(&p1[0], t0);
    let p2 = engine.plan_route(&cfg, "rpm_group", None, t0 + Duration::seconds(5)).expect("p2");
    assert_eq!(p2[0].member_key, "pb:m1:kb");
    assert_eq!(p2[1].member_key, "pa:m1:k1");
    assert!(
        p2[1].reason.contains("rpm limit reached"),
        "reason: {}",
        p2[1].reason
    );

    // After 60s sliding window expires, pa:m1:k1 becomes eligible again.
    let p3 = engine
        .plan_route(&cfg, "rpm_group", None, t0 + Duration::seconds(RPM_WINDOW_SECS as i64 + 1))
        .expect("p3");
    assert_eq!(p3[0].member_key, "pa:m1:k1");

    // ProviderKeyEntry.max_rpm applies across models of the same provider key (provider_id:key_ref).
    let direct_p1 = engine
        .plan_route(&cfg, "pa/m1", None, t0 + Duration::seconds(RPM_WINDOW_SECS as i64 + 1))
        .expect("direct m1");
    assert_eq!(direct_p1[0].member_key, "pa:m1:k1");
    engine.record_request(&direct_p1[0], t0 + Duration::seconds(RPM_WINDOW_SECS as i64 + 1));
    let direct_m2 = engine
        .plan_route(&cfg, "pa/m2", None, t0 + Duration::seconds(RPM_WINDOW_SECS as i64 + 2))
        .expect("direct m2");
    assert_eq!(direct_m2[0].member_key, "pa:m2:k2");
    assert_eq!(direct_m2[1].member_key, "pa:m2:k1");
    assert!(direct_m2[1].reason.contains("rpm limit reached"));

    // Member-level max_rpm window tracks requests independently.
    let mut tracker = HealthTracker::new();
    tracker.record_request("m:1", Some("p:k"), t0);
    tracker.record_request("m:1", Some("p:k"), t0 + Duration::seconds(10));
    tracker.record_request("m:1", Some("p:k"), t0 + Duration::seconds(20));
    assert_eq!(tracker.member_rpm("m:1", t0 + Duration::seconds(20)), 3);
    assert_eq!(tracker.provider_key_rpm("p:k", t0 + Duration::seconds(20)), 3);
    assert_eq!(
        tracker.member_rpm("m:1", t0 + Duration::seconds(RPM_WINDOW_SECS as i64 + 1)),
        2
    );
    assert_eq!(
        tracker.member_rpm("m:1", t0 + Duration::seconds(RPM_WINDOW_SECS as i64 + 21)),
        0
    );
}

#[test]
fn dispatch_time_record_request_throttles_before_completion() {
    let mut cfg = AppConfig::default();
    let mut prov = make_provider("p", &["m"], &[], true);
    prov.keys = vec![ProviderKeyEntry {
        key_ref: "k".into(),
        max_rpm: Some(1),
        ..ProviderKeyEntry::default()
    }];
    prov.sync_key_refs();
    cfg.upsert_provider(prov);

    let engine = RouterEngine::new();
    let t0 = base_time();
    let first = engine.plan_route(&cfg, "p/m", None, t0).expect("first plan");
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].member_key, "p:m:k");

    // Dispatch-time recording makes throttling immediate before the call completes.
    engine.record_request(&first[0], t0);
    let second = engine
        .plan_route(&cfg, "p/m", None, t0 + Duration::seconds(1))
        .expect("second plan");
    assert_eq!(second[0].member_key, "p:m:k");
    assert!(
        second[0].reason.contains("rpm limit reached"),
        "reason: {}",
        second[0].reason
    );

    // Completion success does not double-count the dispatch-time request.
    engine.record_success(&first[0], None, None, 25, t0 + Duration::seconds(2));
    let snapshot = engine.snapshot_health();
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot[0].total_requests, 1);
    assert_eq!(snapshot[0].total_tokens, 25);
}

#[test]
fn completion_recording_does_not_double_count_rpm() {
    let t0 = base_time();
    let mut tracker = HealthTracker::new();

    tracker.record_request("m:1", Some("p:k"), t0);
    tracker.record_success_with_provider_key("m:1", Some("p:k"), 42, t0);
    assert_eq!(tracker.member_rpm("m:1", t0), 1);
    assert_eq!(tracker.provider_key_rpm("p:k", t0), 1);

    tracker.record_request("m:2", Some("p:k2"), t0);
    tracker.record_failure_with_policy("m:2", Some("p:k2"), Some(500), None, 15, 300, t0);
    assert_eq!(tracker.member_rpm("m:2", t0), 1);
    assert_eq!(tracker.provider_key_rpm("p:k2", t0), 1);
}

#[test]
fn tracked_health_and_quota_maps_stay_bounded() {
    let t0 = base_time();

    let mut health = HealthTracker::new();
    for i in 0..(MAX_TRACKED_ENTRIES + 500) {
        let member = format!("p:m:{i}");
        let pk = format!("p:k:{i}");
        health.record_request(&member, Some(&pk), t0 + Duration::milliseconds(i as i64));
    }
    assert!(health.snapshot().len() <= MAX_TRACKED_ENTRIES);
    let latest_idx = MAX_TRACKED_ENTRIES + 499;
    let latest_now = t0 + Duration::milliseconds(latest_idx as i64);
    let latest_member = format!("p:m:{latest_idx}");
    let latest_pk = format!("p:k:{latest_idx}");
    assert_eq!(health.member_rpm(&latest_member, latest_now), 1);
    assert_eq!(health.provider_key_rpm(&latest_pk, latest_now), 1);

    let mut quotas = QuotaTracker::new();
    for i in 0..(MAX_TRACKED_ENTRIES + 500) {
        let member = format!("p:m:{i}");
        let updated = t0 + Duration::milliseconds(i as i64);
        quotas.ingest(make_signal(
            &member,
            "5h",
            50.0,
            Some(t0 + Duration::hours(2)),
            updated,
        ));
    }
    let unique_members: HashSet<String> = quotas
        .snapshot()
        .into_iter()
        .map(|signal| signal.member_key)
        .collect();
    assert!(unique_members.len() <= MAX_TRACKED_ENTRIES);
    assert!(!quotas.active_signals_for(&latest_member, latest_now).is_empty());

    // Expired quota entries are pruned before live entries when capacity is reached.
    let mut expired_quotas = QuotaTracker::new();
    for i in 0..MAX_TRACKED_ENTRIES {
        expired_quotas.ingest(make_signal(
            &format!("expired:{i}"),
            "5h",
            50.0,
            Some(t0 - Duration::hours(1)),
            t0,
        ));
    }
    expired_quotas.ingest(make_signal(
        "live",
        "5h",
        50.0,
        Some(t0 + Duration::hours(1)),
        t0,
    ));
    assert_eq!(expired_quotas.snapshot().len(), 1);
}

#[test]
fn nested_routing_groups_expand_and_reject_cycles() {
    let mut cfg = AppConfig::default();
    cfg.upsert_provider(make_provider("p1", &["m1"], &["k1"], true));
    cfg.upsert_provider(make_provider("p2", &["m2"], &["k2"], true));
    cfg.upsert_provider(make_provider("p3", &["m3"], &["k3"], true));
    cfg.upsert_provider(make_provider("p4", &["m4"], &["k4"], true));

    let mut disabled = make_member("p3", "m3", Some("k3"));
    disabled.enabled = false;
    let child = make_group(
        "child",
        RoutingStrategy::Order,
        0,
        vec![
            GroupMember {
                weight: 2,
                ..make_member("p1", "m1", Some("k1"))
            },
            make_member("p2", "m2", Some("k2")),
            disabled,
        ],
    );
    cfg.upsert_group(child);

    let parent = make_group(
        "parent",
        RoutingStrategy::Order,
        0,
        vec![
            GroupMember {
                provider_id: "group".into(),
                model_id: "child".into(),
                key_ref: None,
                weight: 3,
                enabled: true,
                max_rpm: Some(5),
                target_group: Some("child".into()),
            },
            make_member("p4", "m4", Some("k4")),
        ],
    );
    cfg.upsert_group(parent);

    let engine = RouterEngine::new();
    let t0 = base_time();
    let plan = engine.plan_route(&cfg, "parent", None, t0).expect("nested plan");
    let keys: Vec<&str> = plan.iter().map(|c| c.member_key.as_str()).collect();
    assert_eq!(
        keys,
        vec!["p1:m1:k1", "p2:m2:k2", "p4:m4:k4"],
        "nested child members expanded and disabled member skipped"
    );
    assert_eq!(plan[0].group_id.as_deref(), Some("parent"));

    // Cycle A -> B -> A must fail cleanly without infinite recursion.
    let mut cyclic_cfg = cfg.clone();
    cyclic_cfg.upsert_group(make_group(
        "cyc_a",
        RoutingStrategy::Order,
        0,
        vec![GroupMember {
            provider_id: "group".into(),
            model_id: "cyc_b".into(),
            key_ref: None,
            weight: 1,
            enabled: true,
            max_rpm: None,
            target_group: Some("cyc_b".into()),
        }],
    ));
    cyclic_cfg.upsert_group(make_group(
        "cyc_b",
        RoutingStrategy::Order,
        0,
        vec![GroupMember {
            provider_id: "group".into(),
            model_id: "cyc_a".into(),
            key_ref: None,
            weight: 1,
            enabled: true,
            max_rpm: None,
            target_group: Some("cyc_a".into()),
        }],
    ));
    let err = engine.plan_route(&cyclic_cfg, "cyc_a", None, t0);
    assert!(matches!(err, Err(RouterError::InvalidTarget(_))));
}

#[test]
fn failover_status_policy_and_custom_cooldown_timing() {
    assert!(should_failover(None, &[]));
    assert!(should_failover(Some(402), &[402, 500]));
    assert!(should_failover(Some(500), &[408, 429, 500, 502, 503, 504]));
    assert!(!should_failover(Some(400), &[408, 429, 500, 502, 503, 504]));
    assert!(!should_failover(Some(402), &[408, 429, 500, 502, 503, 504]));

    let mut cfg = sample_config();
    let mut g = cfg.find_group("coding").expect("coding").clone();
    g.max_retries = 2;
    g.cooldown_base_secs = 5;
    g.cooldown_max_secs = 20;
    g.failover_on_statuses = vec![402, 429];
    cfg.upsert_group(g);

    let engine = RouterEngine::new();
    let t0 = base_time();
    let detailed = engine
        .plan_route_detailed(&cfg, "coding", None, t0)
        .expect("detailed plan");
    assert_eq!(detailed.group_id.as_deref(), Some("coding"));
    assert_eq!(detailed.max_retries, 2);
    assert_eq!(detailed.failover_on_statuses, vec![402, 429]);
    assert_eq!(detailed.cooldown_base_secs, 5);
    assert_eq!(detailed.cooldown_max_secs, 20);

    // Custom backoff: 5 -> 10 -> 20 -> capped at 20.
    engine.record_failure_with_policy(&detailed.candidates[0], Some(429), None, 5, 20, t0);
    assert_eq!(
        engine
            .plan_route(&cfg, "coding", None, t0 + Duration::seconds(1))
            .expect("after 1")
            .iter()
            .find(|c| c.member_key == detailed.candidates[0].member_key)
            .map(|c| c.reason.contains("cooldown")),
        Some(true)
    );
    engine.record_failure_with_policy(&detailed.candidates[0], Some(429), None, 5, 20, t0 + Duration::seconds(1));
    engine.record_failure_with_policy(&detailed.candidates[0], Some(429), None, 5, 20, t0 + Duration::seconds(1));
    // After 20s from last failure (t0+21s), recovered; at t0+20s, still cooling.
    let still_cooling = engine
        .plan_route(&cfg, "coding", None, t0 + Duration::seconds(20))
        .expect("still cooling");
    assert_eq!(
        still_cooling.last().map(|c| c.member_key.as_str()),
        Some(detailed.candidates[0].member_key.as_str())
    );
    let recovered = engine
        .plan_route(&cfg, "coding", None, t0 + Duration::seconds(21))
        .expect("recovered");
    assert_eq!(recovered[0].member_key, detailed.candidates[0].member_key);
}

#[test]
fn multikey_direct_and_group_autopool_expansion_respects_disabled_and_key_strategy() {
    let mut cfg = AppConfig::default();
    let mut prov = make_provider("p", &["m1", "m2"], &[], true);
    prov.keys = vec![
        ProviderKeyEntry {
            key_ref: "k1".into(),
            enabled: false,
            ..ProviderKeyEntry::default()
        },
        ProviderKeyEntry {
            key_ref: "k2".into(),
            enabled: true,
            cooldown_secs: Some(12),
            ..ProviderKeyEntry::default()
        },
        ProviderKeyEntry {
            key_ref: "k3".into(),
            enabled: true,
            ..ProviderKeyEntry::default()
        },
    ];
    prov.sync_key_refs();
    // Disable model m2.
    prov.models[1].enabled = false;
    cfg.upsert_provider(prov);

    // Bare model name of disabled model must not resolve to p.
    assert!(matches!(
        ModelTarget::parse("m2", &cfg),
        Err(RouterError::TargetNotFound(_))
    ));

    let engine = RouterEngine::new();
    let t0 = base_time();

    // Direct route expands only enabled keys, skipping disabled k1.
    let direct = engine.plan_route(&cfg, "p/m1", None, t0).expect("direct m1");
    assert_eq!(
        direct
            .iter()
            .map(|c| c.key_ref.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("k2"), Some("k3")]
    );
    assert_eq!(direct[0].cooldown_secs, Some(12));

    // Direct route to disabled model rejects.
    assert!(matches!(
        engine.plan_route(&cfg, "p/m2", None, t0),
        Err(RouterError::NoEligibleMembers(_))
    ));

    // Group auto-pool member (key_ref: None) expands over enabled keys.
    cfg.upsert_group(make_group(
        "autopool",
        RoutingStrategy::Order,
        0,
        vec![make_member("p", "m1", None)],
    ));
    let group_plan = engine.plan_route(&cfg, "autopool", None, t0).expect("autopool");
    assert_eq!(
        group_plan
            .iter()
            .map(|c| c.key_ref.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("k2"), Some("k3")]
    );

    // Explicit disabled key_ref in group member is skipped.
    cfg.upsert_group(make_group(
        "disabled_key_group",
        RoutingStrategy::Order,
        0,
        vec![make_member("p", "m1", Some("k1"))],
    ));
    assert!(matches!(
        engine.plan_route(&cfg, "disabled_key_group", None, t0),
        Err(RouterError::NoEligibleMembers(_))
    ));
}

#[test]
fn stable_session_fingerprint_prefers_explicit_header_over_content_fields() {
    // Explicit affinity header survives model switches and prompt changes.
    let h1 = compute_stable_session_fingerprint(
        Some("  session-abc-123  "),
        "client-1",
        "coding",
        Some("sys prompt A"),
        "hello turn 1",
    );
    let h2 = compute_stable_session_fingerprint(
        Some("session-abc-123"),
        "client-1",
        "other-model",
        Some("different sys prompt"),
        "different user message",
    );
    assert_eq!(h1, h2);
    assert_eq!(h1.len(), 64);

    // Different client_id isolates header affinity.
    let h_other_client = compute_stable_session_fingerprint(
        Some("session-abc-123"),
        "client-2",
        "coding",
        None,
        "hello",
    );
    assert_ne!(h1, h_other_client);

    // Blank/None header falls back to content fields.
    let c1 = compute_stable_session_fingerprint(
        Some("   "),
        "client-1",
        "coding",
        Some("sys A"),
        "first user",
    );
    let c2 = compute_stable_session_fingerprint(
        None,
        "client-1",
        "coding",
        Some("sys A"),
        "first user",
    );
    let c3 = compute_stable_session_fingerprint(
        None,
        "client-1",
        "coding",
        Some("sys B"),
        "first user",
    );
    assert_eq!(c1, c2);
    assert_ne!(c1, c3);
    assert_ne!(h1, c1);
}

#[test]
fn cache_aware_sticky_auto_handles_small_prompts_vendor_ttls_and_direct_sessions() {
    let mut cfg = AppConfig::default();
    let mut anthropic = make_provider("anthropic", &["claude-sonnet"], &["a1", "a2"], true);
    anthropic.protocol = WireProtocol::Anthropic;
    let mut deepseek = make_provider("deepseek", &["deepseek-chat"], &["d1", "d2"], true);
    deepseek.protocol = WireProtocol::OpenAiChat;
    deepseek.key_strategy = RoutingStrategy::Rotate;
    let mut openai_resp = make_provider("oai", &["gpt-5"], &["r1", "r2"], true);
    openai_resp.protocol = WireProtocol::OpenAiResponses;
    openai_resp.key_strategy = RoutingStrategy::Rotate;

    cfg.upsert_provider(anthropic);
    cfg.upsert_provider(deepseek);
    cfg.upsert_provider(openai_resp);

    let mut auto_group = make_group(
        "auto_grp",
        RoutingStrategy::Rotate,
        120,
        vec![
            make_member("anthropic", "claude-sonnet", Some("a1")),
            make_member("anthropic", "claude-sonnet", Some("a2")),
        ],
    );
    auto_group.sticky_mode = StickyMode::Auto;
    cfg.upsert_group(auto_group.clone());

    let mut ds_group = make_group(
        "ds_grp",
        RoutingStrategy::Rotate,
        300,
        vec![
            make_member("deepseek", "deepseek-chat", Some("d1")),
            make_member("deepseek", "deepseek-chat", Some("d2")),
        ],
    );
    ds_group.sticky_mode = StickyMode::Auto;
    cfg.upsert_group(ds_group.clone());

    let mut on_group = make_group(
        "on_grp",
        RoutingStrategy::Rotate,
        300,
        vec![
            make_member("anthropic", "claude-sonnet", Some("a1")),
            make_member("anthropic", "claude-sonnet", Some("a2")),
        ],
    );
    on_group.sticky_mode = StickyMode::On;
    cfg.upsert_group(on_group.clone());

    let engine = RouterEngine::new();
    let t0 = base_time();

    // 1. Small prompt in StickyMode::Auto (< 1024 tokens): sticks for 60s continuation window only.
    let fp_small = compute_stable_session_fingerprint(Some("small-sess"), "c1", "auto_grp", None, "");
    let p1 = engine
        .plan_route(&cfg, "auto_grp", Some(&fp_small), t0)
        .expect("p1");
    let chosen = p1[0].member_key.clone();
    engine.record_success(&p1[0], Some(&auto_group), Some(&fp_small), 200, t0);
    engine.record_cache_activity_at("auto_grp", &fp_small, "anthropic", &chosen, 0, 200, t0);

    let within_short = engine
        .plan_route(
            &cfg,
            "auto_grp",
            Some(&fp_small),
            t0 + Duration::seconds(AUTO_SHORT_STICKY_TTL_SECS as i64 - 15),
        )
        .expect("within 60s");
    assert_eq!(within_short[0].member_key, chosen);
    assert!(engine.recent_decisions(1)[0].sticky_hit);

    let after_short = engine
        .plan_route(
            &cfg,
            "auto_grp",
            Some(&fp_small),
            t0 + Duration::seconds(AUTO_SHORT_STICKY_TTL_SECS as i64 + 1),
        )
        .expect("after 60s");
    assert_ne!(after_short[0].member_key, chosen);
    assert!(!engine.recent_decisions(1)[0].sticky_hit);

    // 2. Cache-worth prompt (>= 1024) on Anthropic: sticks for sticky_ttl_secs.max(300) = 300s.
    let fp_warm = compute_stable_session_fingerprint(Some("warm-sess"), "c1", "auto_grp", None, "");
    let w1 = engine
        .plan_route(&cfg, "auto_grp", Some(&fp_warm), t0)
        .expect("w1");
    let warm_key = w1[0].member_key.clone();
    // Calling record_cache_activity BEFORE record_success must NOT insert a new sticky pin.
    engine.record_cache_activity_at("auto_grp", &fp_warm, "anthropic", &warm_key, 2048, 500, t0);
    // After record_success pins the entry, record_cache_activity refreshes its cache-worth TTL.
    engine.record_success(&w1[0], Some(&auto_group), Some(&fp_warm), 2548, t0);
    engine.record_cache_activity_at("auto_grp", &fp_warm, "anthropic", &warm_key, 2048, 500, t0);

    let w2 = engine
        .plan_route(&cfg, "auto_grp", Some(&fp_warm), t0 + Duration::seconds(200))
        .expect("w2 at 200s");
    assert_eq!(w2[0].member_key, warm_key);
    assert!(engine.recent_decisions(1)[0].sticky_hit);

    let w3 = engine
        .plan_route(&cfg, "auto_grp", Some(&fp_warm), t0 + Duration::seconds(301))
        .expect("w3 at 301s");
    assert_ne!(w3[0].member_key, warm_key);
    assert!(!engine.recent_decisions(1)[0].sticky_hit);

    // 3. DeepSeek / OpenAiResponses cold cache TTL is 3600s.
    assert_eq!(
        vendor_cache_ttl_secs("deepseek", None, 300),
        VENDOR_LONG_CACHE_TTL_SECS
    );
    assert_eq!(
        vendor_cache_ttl_secs("codex", None, 300),
        VENDOR_LONG_CACHE_TTL_SECS
    );
    assert_eq!(
        vendor_cache_ttl_secs("oai", Some(WireProtocol::OpenAiResponses), 300),
        VENDOR_LONG_CACHE_TTL_SECS
    );
    assert_eq!(vendor_cache_ttl_secs("anthropic", None, 120), 300);

    let fp_ds = compute_stable_session_fingerprint(Some("ds-sess"), "c1", "ds_grp", None, "");
    let d1 = engine.plan_route(&cfg, "ds_grp", Some(&fp_ds), t0).expect("d1");
    let ds_key = d1[0].member_key.clone();
    engine.record_success(&d1[0], Some(&ds_group), Some(&fp_ds), 4096, t0);
    engine.record_cache_activity_at("ds_grp", &fp_ds, "deepseek", &ds_key, 0, 4096, t0);

    let d2 = engine
        .plan_route(&cfg, "ds_grp", Some(&fp_ds), t0 + Duration::seconds(1800))
        .expect("d2 at 30m");
    assert_eq!(d2[0].member_key, ds_key);
    assert!(engine.recent_decisions(1)[0].sticky_hit);

    let d3 = engine
        .plan_route(&cfg, "ds_grp", Some(&fp_ds), t0 + Duration::seconds(3601))
        .expect("d3 at 60m+1s");
    assert_ne!(d3[0].member_key, ds_key);
    assert!(!engine.recent_decisions(1)[0].sticky_hit);

    // 4. StickyMode::On always pins for sticky_ttl_secs even on small prompts.
    let fp_on = compute_stable_session_fingerprint(Some("on-sess"), "c1", "on_grp", None, "");
    let o1 = engine.plan_route(&cfg, "on_grp", Some(&fp_on), t0).expect("o1");
    let on_key = o1[0].member_key.clone();
    engine.record_success(&o1[0], Some(&on_group), Some(&fp_on), 50, t0);
    engine.record_cache_activity_at("on_grp", &fp_on, "anthropic", &on_key, 0, 50, t0);

    let o2 = engine
        .plan_route(&cfg, "on_grp", Some(&fp_on), t0 + Duration::seconds(200))
        .expect("o2 at 200s");
    assert_eq!(o2[0].member_key, on_key);
    assert!(engine.recent_decisions(1)[0].sticky_hit);

    // 5. Direct multi-key route with session_fingerprint (`plan_direct_with_session`) pins OpenAiResponses for 3600s.
    let fp_direct = compute_stable_session_fingerprint(Some("direct-sess"), "c1", "oai/gpt-5", None, "");
    let dr1 = engine
        .plan_direct_with_session(&cfg, "oai", "gpt-5", Some(&fp_direct), t0)
        .expect("dr1");
    let dr_key = dr1.candidates[0].member_key.clone();
    engine.record_success(&dr1.candidates[0], None, Some(&fp_direct), 1500, t0);
    engine.record_cache_activity_at("direct:oai:gpt-5", &fp_direct, "oai", &dr_key, 1500, 1500, t0);

    let dr2 = engine
        .plan_direct_with_session(
            &cfg,
            "oai",
            "gpt-5",
            Some(&fp_direct),
            t0 + Duration::seconds(2400),
        )
        .expect("dr2 at 40m");
    assert_eq!(dr2.candidates[0].member_key, dr_key);
    assert!(dr2.candidates[0].reason.contains("sticky"));
    assert!(engine.recent_decisions(1)[0].sticky_hit);
}

#[test]
fn aggregator_deepseek_models_get_long_cache_ttl_and_combined_prompt_worth_without_zero_downgrade() {
    assert_eq!(
        vendor_cache_ttl_secs_for_model(
            "workbuddy",
            Some("deepseek-v4.1-flash"),
            Some(WireProtocol::OpenAiChat),
            300,
        ),
        VENDOR_LONG_CACHE_TTL_SECS
    );
    assert_eq!(
        vendor_cache_ttl_secs_for_model(
            "TokenCake",
            Some("deepseek/deepseek-v4.1-flash"),
            Some(WireProtocol::OpenAiChat),
            300,
        ),
        VENDOR_LONG_CACHE_TTL_SECS
    );
    assert_eq!(
        vendor_cache_ttl_secs_for_model(
            "TokenCake",
            Some("z-ai/glm-5.3"),
            Some(WireProtocol::OpenAiChat),
            120,
        ),
        300
    );

    let mut cfg = AppConfig::default();
    let mut wb = make_provider("workbuddy", &["deepseek-v4.1-flash"], &[], true);
    wb.protocol = WireProtocol::OpenAiChat;
    let mut tc = make_provider("TokenCake", &["deepseek/deepseek-v4.1-flash"], &["k1"], true);
    tc.protocol = WireProtocol::OpenAiChat;
    cfg.upsert_provider(wb);
    cfg.upsert_provider(tc);

    let mut grp = make_group(
        "deepseek-flash",
        RoutingStrategy::Rotate,
        300,
        vec![
            make_member("workbuddy", "deepseek-v4.1-flash", None),
            make_member("TokenCake", "deepseek/deepseek-v4.1-flash", Some("k1")),
        ],
    );
    grp.sticky_mode = StickyMode::Auto;
    cfg.upsert_group(grp.clone());

    let engine = RouterEngine::new();
    let t0 = base_time();
    let fp = compute_stable_session_fingerprint(
        Some("conv-ds-1"),
        "c1",
        "group/deepseek-flash",
        None,
        "",
    );

    // 1. Split prompt (600 cached + 600 uncached = 1200 >= 1024) on workbuddy DeepSeek model
    //    qualifies as warm cache and inherits 1-hour DeepSeek TTL (3600s).
    let p1 = engine
        .plan_route(&cfg, "deepseek-flash", Some(&fp), t0)
        .expect("p1");
    let chosen = p1[0].member_key.clone();
    engine.record_success(&p1[0], Some(&grp), Some(&fp), 1200, t0);
    engine.record_cache_activity_at("deepseek-flash", &fp, &p1[0].provider_id, &chosen, 600, 600, t0);

    // Still sticky at 30 minutes despite sticky_ttl_secs=300 and provider_id="workbuddy".
    let p2 = engine
        .plan_route(&cfg, "deepseek-flash", Some(&fp), t0 + Duration::seconds(1800))
        .expect("p2 at 30m");
    assert_eq!(p2[0].member_key, chosen);
    assert!(engine.recent_decisions(1)[0].sticky_hit);

    // 2. Follow-up turn whose upstream omits usage (0, 0) refreshes activity without
    //    downgrading the warm session down to the 60s small-prompt window.
    let t1 = t0 + Duration::seconds(1800);
    engine.record_success(&p2[0], Some(&grp), Some(&fp), 0, t1);
    engine.record_cache_activity_at("deepseek-flash", &fp, &p2[0].provider_id, &chosen, 0, 0, t1);

    let p3 = engine
        .plan_route(&cfg, "deepseek-flash", Some(&fp), t1 + Duration::seconds(1800))
        .expect("p3 30m after zero-usage turn");
    assert_eq!(p3[0].member_key, chosen);
    assert!(engine.recent_decisions(1)[0].sticky_hit);

    // Expires after 3601s of inactivity from last activity.
    let p4 = engine
        .plan_route(&cfg, "deepseek-flash", Some(&fp), t1 + Duration::seconds(3601))
        .expect("p4 after 1h");
    assert_ne!(p4[0].member_key, chosen);
    assert!(!engine.recent_decisions(1)[0].sticky_hit);
}

#[test]
fn key_level_cooldown_on_401_403_429_vs_model_only_cooldown_on_404_5xx() {
    let mut cfg = AppConfig::default();
    cfg.upsert_provider(make_provider(
        "anthropic",
        &["claude-sonnet", "claude-haiku"],
        &["k1", "k2"],
        true,
    ));

    let engine = RouterEngine::new();
    let t0 = base_time();

    assert!(is_key_level_cooldown_status(Some(401)));
    assert!(is_key_level_cooldown_status(Some(403)));
    assert!(is_key_level_cooldown_status(Some(429)));
    assert!(!is_key_level_cooldown_status(Some(404)));
    assert!(!is_key_level_cooldown_status(Some(503)));
    assert!(!is_key_level_cooldown_status(None));

    // 1. 404 on sonnet/k1 cools down ONLY sonnet/k1; haiku/k1 stays healthy.
    let sonnet = engine
        .plan_route(&cfg, "anthropic/claude-sonnet", None, t0)
        .expect("sonnet");
    assert_eq!(sonnet[0].member_key, "anthropic:claude-sonnet:k1");
    engine.record_failure(&sonnet[0], Some(404), None, t0);

    assert_eq!(engine.key_cooldown_remaining_secs_at("anthropic", "k1", t0), None);
    let sonnet_after_404 = engine
        .plan_route(&cfg, "anthropic/claude-sonnet", None, t0 + Duration::seconds(1))
        .expect("sonnet after 404");
    assert_eq!(sonnet_after_404[0].key_ref.as_deref(), Some("k2"));
    let haiku_after_404 = engine
        .plan_route(&cfg, "anthropic/claude-haiku", None, t0 + Duration::seconds(1))
        .expect("haiku after 404");
    assert_eq!(
        haiku_after_404[0].key_ref.as_deref(),
        Some("k1"),
        "404 must NOT poison other models on the same API key"
    );

    // 2. 401 without Retry-After on sonnet/k1 triggers KEY-LEVEL cooldown across ALL models!
    engine.record_failure(&sonnet[0], Some(401), None, t0 + Duration::seconds(2));
    let rem = engine.key_cooldown_remaining_secs_at("anthropic", "k1", t0 + Duration::seconds(2));
    assert_eq!(rem, Some(BASE_COOLDOWN_SECS));

    let haiku_after_401 = engine
        .plan_route(&cfg, "anthropic/claude-haiku", None, t0 + Duration::seconds(3))
        .expect("haiku after 401");
    assert_eq!(
        haiku_after_401[0].key_ref.as_deref(),
        Some("k2"),
        "401 must immediately cool down k1 across all models"
    );
    assert!(haiku_after_401[1].reason.contains("cooldown"));

    // 3. record_success clears both member-level and key-level cooldowns immediately.
    engine.record_success(&haiku_after_401[1], None, None, 100, t0 + Duration::seconds(4));
    assert_eq!(
        engine.key_cooldown_remaining_secs_at("anthropic", "k1", t0 + Duration::seconds(4)),
        None
    );

    // 4. 429 with Retry-After triggers key-level cooldown and HealthTracker::cooldown_remaining_secs returns max.
    let mut tracker = HealthTracker::new();
    tracker.record_failure_with_policy(
        "p:m1:k1",
        Some("p:k1"),
        Some(429),
        Some(45),
        15,
        300,
        t0,
    );
    assert!(tracker.is_cooling_down_for("p:m2:k1", Some("p:k1"), t0 + Duration::seconds(10)));
    assert_eq!(
        tracker.cooldown_remaining_secs("p:m2:k1", Some("p:k1"), t0 + Duration::seconds(10)),
        Some(35)
    );
    // Member has longer cooldown (60s) than key (35s remaining) -> max is returned.
    tracker.record_failure_with_policy(
        "p:m2:k1",
        Some("p:k1"),
        Some(503),
        Some(60),
        15,
        300,
        t0 + Duration::seconds(10),
    );
    assert_eq!(
        tracker.cooldown_remaining_secs("p:m2:k1", Some("p:k1"), t0 + Duration::seconds(10)),
        Some(60)
    );
}

#[test]
fn client_key_sliding_window_rpm_enforces_limit_and_reports_retry_after() {
    let engine = RouterEngine::new();
    let t0 = base_time();

    // rpm_limit == 0 is unlimited.
    assert_eq!(engine.check_and_record_client_rpm_at("ck_unlim", 0, t0), Ok(()));

    // Limit = 2 requests per 60s.
    assert_eq!(engine.check_and_record_client_rpm_at("ck_1", 2, t0), Ok(()));
    assert_eq!(
        engine.check_and_record_client_rpm_at("ck_1", 2, t0 + Duration::seconds(20)),
        Ok(())
    );
    // 3rd request at t0+25s is rejected; oldest request at t0 expires at t0+60s -> retry_after = 35s.
    assert_eq!(
        engine.check_and_record_client_rpm_at("ck_1", 2, t0 + Duration::seconds(25)),
        Err(35)
    );
    // Different client key has independent quota.
    assert_eq!(
        engine.check_and_record_client_rpm_at("ck_2", 2, t0 + Duration::seconds(25)),
        Ok(())
    );
    // At t0+61s, the t0 request falls out of the 60s window -> allowed again!
    assert_eq!(
        engine.check_and_record_client_rpm_at("ck_1", 2, t0 + Duration::seconds(61)),
        Ok(())
    );
    // Next immediate request at t0+61s hits limit (t0+20s and t0+61s active); oldest is t0+20s -> expires at t0+80s -> 19s.
    assert_eq!(
        engine.check_and_record_client_rpm_at("ck_1", 2, t0 + Duration::seconds(61)),
        Err(19)
    );
}

#[test]
fn header_parsing_supports_anthropic_standard_ietf_ratelimit_and_clear_retry_after() {
    let t0 = base_time();
    let reset_rfc3339 = (t0 + Duration::minutes(1)).to_rfc3339();

    // 1. Standard Anthropic headers (requests, tokens, input_tokens, output_tokens).
    let anthropic_headers = vec![
        ("anthropic-ratelimit-requests-remaining".into(), "40".into()),
        ("anthropic-ratelimit-requests-limit".into(), "50".into()),
        ("anthropic-ratelimit-requests-reset".into(), reset_rfc3339.clone()),
        ("anthropic-ratelimit-tokens-remaining".into(), "15000".into()),
        ("anthropic-ratelimit-tokens-limit".into(), "100000".into()),
        ("anthropic-ratelimit-tokens-reset".into(), reset_rfc3339.clone()),
        ("anthropic-ratelimit-input-tokens-remaining".into(), "30000".into()),
        ("anthropic-ratelimit-input-tokens-limit".into(), "80000".into()),
        ("anthropic-ratelimit-input-tokens-reset".into(), reset_rfc3339.clone()),
        ("anthropic-ratelimit-output-tokens-remaining".into(), "4000".into()),
        ("anthropic-ratelimit-output-tokens-limit".into(), "16000".into()),
        ("anthropic-ratelimit-output-tokens-reset".into(), reset_rfc3339),
    ];
    let signals = parse_ratelimit_headers("anthropic:claude-sonnet:k1", &anthropic_headers, t0);
    let by_win: BTreeMap<_, _> = signals.into_iter().map(|s| (s.window_name.clone(), s)).collect();

    assert!((by_win.get("requests").expect("requests").remaining_pct - 80.0).abs() < 1e-6);
    assert_eq!(
        by_win.get("requests").expect("requests").resets_at,
        Some(t0 + Duration::minutes(1))
    );
    assert!((by_win.get("tokens").expect("tokens").remaining_pct - 15.0).abs() < 1e-6);
    assert!((by_win.get("input_tokens").expect("input_tokens").remaining_pct - 37.5).abs() < 1e-6);
    assert!((by_win.get("output_tokens").expect("output_tokens").remaining_pct - 25.0).abs() < 1e-6);

    // 2. Standard IETF ratelimit-* headers (without x- prefix).
    let ietf_headers = vec![
        ("RateLimit-Remaining".into(), "30".into()),
        ("RateLimit-Limit".into(), "60".into()),
        ("RateLimit-Reset".into(), "45".into()),
    ];
    let ietf_signals = parse_ratelimit_headers("custom:m1:k1", &ietf_headers, t0);
    assert_eq!(ietf_signals.len(), 1);
    assert_eq!(ietf_signals[0].window_name, "requests");
    assert!((ietf_signals[0].remaining_pct - 50.0).abs() < 1e-6);
    assert_eq!(ietf_signals[0].resets_at, Some(t0 + Duration::seconds(45)));

    // 3. Stale retry_after clearing on healthy record_success.
    let cfg = sample_config();
    let engine = RouterEngine::new();
    let plan = engine.plan_route(&cfg, "coding", None, t0).expect("plan");
    let first = &plan[0];

    engine.ingest_quotas(vec![
        make_signal(&first.member_key, "5h", 60.0, Some(t0 + Duration::hours(2)), t0),
        make_signal(&first.member_key, "retry_after", 0.0, Some(t0 + Duration::seconds(120)), t0),
    ]);
    // While retry_after is active, first member is exhausted and deprioritized.
    let during_ra = engine
        .plan_route(&cfg, "coding", None, t0 + Duration::seconds(1))
        .expect("during ra");
    assert_ne!(during_ra[0].member_key, first.member_key);

    // A healthy 200 OK via record_success clears retry_after while preserving the 5h signal!
    engine.record_success(first, None, None, 100, t0 + Duration::seconds(2));
    let after_ok = engine
        .plan_route(&cfg, "coding", None, t0 + Duration::seconds(3))
        .expect("after ok");
    assert_eq!(after_ok[0].member_key, first.member_key);
    let stored = engine.snapshot_quotas();
    assert!(stored.iter().any(|s| s.window_name == "5h"));
    assert!(stored.iter().all(|s| s.window_name != "retry_after"));
}

#[test]
fn pace_hold_guard_demotes_over_paced_members_and_respects_safeguards() {
    let mut cfg = sample_config();
    let mut g = make_group(
        "paced",
        RoutingStrategy::Order,
        0,
        vec![
            make_member("anthropic", "claude-sonnet", Some("key:a1")),
            make_member("anthropic", "claude-sonnet", Some("key:a2")),
        ],
    );
    g.pace_hold = true;
    g.quota_reserve_pct = 0.0;
    cfg.upsert_group(g.clone());

    let engine = RouterEngine::new();
    let t0 = base_time();
    let a1 = "anthropic:claude-sonnet:key:a1";
    let a2 = "anthropic:claude-sonnet:key:a2";

    // Case 1: Over-paced on 5h window: 4h left => elapsed = 20%, remaining = 60% => used = 40% > 20% + 2%.
    engine.ingest_quota(make_signal(a1, "5h", 60.0, Some(t0 + Duration::hours(4)), t0));
    let p1 = engine.plan_route(&cfg, "paced", None, t0).expect("p1");
    assert_eq!(p1[0].member_key, a2, "over-paced a1 must be demoted behind healthy a2");
    assert_eq!(p1[1].member_key, a1);
    assert!(p1[1].reason.contains("pace hold"), "reason: {}", p1[1].reason);

    // If a2 is exhausted, pace-held a1 still comes BEFORE exhausted a2 as fallback!
    engine.ingest_quota(make_signal(a2, "5h", 0.0, Some(t0 + Duration::hours(3)), t0));
    let fallback = engine.plan_route(&cfg, "paced", None, t0).expect("fallback");
    assert_eq!(fallback[0].member_key, a1);
    assert_eq!(fallback[1].member_key, a2);

    // Case 2: Start grace (pace_room = 5.0%): elapsed = 1% (4h57m left), used = 4.5% (< 5.0%) -> NOT held!
    let engine2 = RouterEngine::new();
    engine2.ingest_quota(make_signal(
        a1,
        "5h",
        95.5,
        Some(t0 + Duration::minutes(297)),
        t0,
    ));
    let p2 = engine2.plan_route(&cfg, "paced", None, t0).expect("p2");
    assert_eq!(p2[0].member_key, a1, "start grace (<5% used) must NOT pace-hold");

    // Case 3: Hysteresis (pace_step = 2.0%): elapsed = 20% (4h left), used = 21.5% (<= 22%) -> NOT held!
    let engine3 = RouterEngine::new();
    engine3.ingest_quota(make_signal(a1, "5h", 78.5, Some(t0 + Duration::hours(4)), t0));
    let p3 = engine3.plan_route(&cfg, "paced", None, t0).expect("p3");
    assert_eq!(p3[0].member_key, a1, "within 2% hysteresis must NOT pace-hold");

    // Case 4: End-of-window release (pace_last = 5.0%): elapsed = 96% (12m left of 5h), used = 98% -> NOT held!
    let engine4 = RouterEngine::new();
    engine4.ingest_quota(make_signal(
        a1,
        "5h",
        2.0,
        Some(t0 + Duration::minutes(12)),
        t0,
    ));
    let p4 = engine4.plan_route(&cfg, "paced", None, t0).expect("p4");
    assert_eq!(
        p4[0].member_key, a1,
        "end-of-window release (>=95% elapsed) must NOT pace-hold"
    );

    // Case 5: pace_hold = false does NOT demote over-paced member.
    g.pace_hold = false;
    cfg.upsert_group(g);
    let engine5 = RouterEngine::new();
    engine5.ingest_quota(make_signal(a1, "5h", 50.0, Some(t0 + Duration::hours(4)), t0));
    let p5 = engine5.plan_route(&cfg, "paced", None, t0).expect("p5");
    assert_eq!(p5[0].member_key, a1);
}

#[test]
fn reset_epoch_millis_bounds_and_parse_retry_after_secs() {
    let now = base_time();
    let expected_reset = now + Duration::minutes(30);
    let expected_millis = expected_reset.timestamp_millis();

    // Valid millisecond Unix epoch parses correctly.
    let signals = parse_ratelimit_headers(
        "p:m",
        &[
            ("anthropic-ratelimit-unified-5h-utilization".into(), "0.5".into()),
            (
                "anthropic-ratelimit-unified-5h-reset".into(),
                expected_millis.to_string(),
            ),
        ],
        now,
    );
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].resets_at, Some(expected_reset));

    // Bogus far-future epoch (e.g. year 57000 AD) and stale past epoch (< now - 1d) are rejected.
    let far_future = (now + Duration::days(365 * 20)).timestamp_millis();
    let stale_past = (now - Duration::days(3)).timestamp();
    for bad in [far_future.to_string(), stale_past.to_string()] {
        let sigs = parse_ratelimit_headers(
            "p:m",
            &[
                ("anthropic-ratelimit-unified-5h-utilization".into(), "0.5".into()),
                ("anthropic-ratelimit-unified-5h-reset".into(), bad),
            ],
            now,
        );
        assert_eq!(sigs.len(), 1);
        assert_eq!(sigs[0].resets_at, None);
    }

    // parse_retry_after_secs edge cases.
    assert_eq!(parse_retry_after_secs("0", now), None);
    assert_eq!(parse_retry_after_secs("0.0", now), None);
    assert_eq!(parse_retry_after_secs("-5", now), None);
    assert_eq!(parse_retry_after_secs("invalid", now), None);
    assert_eq!(parse_retry_after_secs("0.2", now), Some(1));
    assert_eq!(parse_retry_after_secs("1.5", now), Some(2));
    assert_eq!(parse_retry_after_secs("45", now), Some(45));
    let past_http = (now - Duration::seconds(10)).to_rfc2822();
    let future_http = (now + Duration::seconds(25)).to_rfc2822();
    assert_eq!(parse_retry_after_secs(&past_http, now), None);
    assert_eq!(parse_retry_after_secs(&future_http, now), Some(25));
    let future_rfc3339 = (now + Duration::seconds(12)).to_rfc3339();
    assert_eq!(parse_retry_after_secs(&future_rfc3339, now), Some(12));
}

#[test]
fn retry_after_zero_falls_back_to_backoff_instead_of_clearing_cooldown() {
    let now = base_time();
    let mut health = HealthTracker::new();
    health.record_failure_with_policy(
        "p:m:k1",
        Some("p:k1"),
        Some(429),
        Some(0),
        BASE_COOLDOWN_SECS,
        MAX_COOLDOWN_SECS,
        now,
    );
    assert_eq!(
        health.cooldown_remaining_secs("p:m:k1", Some("p:k1"), now),
        Some(BASE_COOLDOWN_SECS)
    );
    assert_eq!(
        health.key_cooldown_remaining_secs("p", "k1", now),
        Some(BASE_COOLDOWN_SECS)
    );

    // A non-cooldown status (400) with Retry-After: 0 must NOT clear an existing cooldown.
    let later = now + Duration::seconds(2);
    health.record_failure_with_policy(
        "p:m:k1",
        Some("p:k1"),
        Some(400),
        Some(0),
        BASE_COOLDOWN_SECS,
        MAX_COOLDOWN_SECS,
        later,
    );
    assert!(health.is_cooling_down_for("p:m:k1", Some("p:k1"), later));
}

#[test]
fn nested_group_diamond_dedupes_members_and_enforces_depth_cap() {
    let now = base_time();
    let mut cfg = AppConfig::default();
    cfg.upsert_provider(make_provider("p", &["m"], &["k1"], true));

    // Leaf group with m (weight 2, max_rpm 10).
    let leaf = RoutingGroup {
        id: "leaf".into(),
        name: "leaf".into(),
        strategy: RoutingStrategy::Weighted,
        members: vec![GroupMember {
            provider_id: "p".into(),
            model_id: "m".into(),
            key_ref: Some("k1".into()),
            weight: 2,
            enabled: true,
            max_rpm: Some(10),
            target_group: None,
        }],
        ..RoutingGroup::default()
    };
    cfg.upsert_group(leaf);

    // Diamond root references leaf twice with different max_rpm (5 and 20).
    let root = RoutingGroup {
        id: "diamond".into(),
        name: "diamond".into(),
        strategy: RoutingStrategy::Weighted,
        members: vec![
            GroupMember {
                provider_id: String::new(),
                model_id: String::new(),
                key_ref: None,
                weight: 1,
                enabled: true,
                max_rpm: Some(5),
                target_group: Some("leaf".into()),
            },
            GroupMember {
                provider_id: String::new(),
                model_id: String::new(),
                key_ref: None,
                weight: 3,
                enabled: true,
                max_rpm: Some(20),
                target_group: Some("leaf".into()),
            },
        ],
        ..RoutingGroup::default()
    };
    cfg.upsert_group(root);

    let engine = RouterEngine::new();
    let plan = engine.plan_route(&cfg, "diamond", None, now).expect("diamond");
    assert_eq!(plan.len(), 1, "diamond duplicates must deduplicate by member_key");
    // Combined weight = (1 * 2) + (3 * 2) = 8.
    assert!(plan[0].reason.contains("8"), "unexpected reason: {}", plan[0].reason);

    // Enforce stricter min(5, 20) = 5 RPM: after 5 requests, member is RPM-limited.
    for i in 0..5 {
        engine.record_request(&plan[0], now + Duration::seconds(i));
    }
    let after_rpm = engine.plan_route(&cfg, "diamond", None, now + Duration::seconds(6)).expect("rpm");
    assert!(after_rpm[0].reason.contains("rpm limit reached (5/5 RPM)"));

    // Depth chain > 8 must fail with RouterError::InvalidTarget.
    for d in 0..=9 {
        let next = if d == 9 {
            None
        } else {
            Some(format!("chain_{}", d + 1))
        };
        let member = match next {
            Some(target) => GroupMember {
                provider_id: String::new(),
                model_id: String::new(),
                key_ref: None,
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: Some(target),
            },
            None => GroupMember {
                provider_id: "p".into(),
                model_id: "m".into(),
                key_ref: Some("k1".into()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
        };
        cfg.upsert_group(RoutingGroup {
            id: format!("chain_{d}"),
            name: format!("chain_{d}"),
            members: vec![member],
            ..RoutingGroup::default()
        });
    }
    let err = engine
        .plan_route(&cfg, "chain_0", None, now)
        .expect_err("deep nesting must fail");
    assert!(matches!(err, RouterError::InvalidTarget(_)));

    // Exact depth 8 (chain_1 -> ... -> chain_9) succeeds.
    assert_eq!(engine.plan_route(&cfg, "chain_1", None, now).expect("depth 8").len(), 1);
}

#[test]
fn try_acquire_rpm_is_atomic_under_contention_and_respects_both_limits() {
    let now = base_time();
    let mut cfg = AppConfig::default();
    cfg.upsert_provider(make_provider("p", &["m"], &["k1"], true));
    let engine = Arc::new(RouterEngine::new());
    let cand = engine.plan_route(&cfg, "p/m", None, now).expect("plan")[0].clone();

    // Concurrent race for member_max_rpm = 5 across 16 threads: exactly 5 succeed.
    let mut handles = Vec::new();
    for _ in 0..16 {
        let eng = Arc::clone(&engine);
        let c = cand.clone();
        handles.push(thread::spawn(move || eng.try_acquire_rpm(&c, Some(5), None, now)));
    }
    let acquired: usize = handles
        .into_iter()
        .map(|h| usize::from(h.join().expect("join")))
        .sum();
    assert_eq!(acquired, 5);
    assert!(!engine.try_acquire_rpm(&cand, Some(5), None, now));

    // key_max_rpm = 6 allows only 1 more request on the shared key.
    assert!(engine.try_acquire_rpm(&cand, None, Some(6), now));
    assert!(!engine.try_acquire_rpm(&cand, None, Some(6), now));
}

#[test]
fn record_cache_activity_never_re_inserts_unpinned_and_single_key_direct_skips_sticky() {
    let now = base_time();
    let mut cfg = AppConfig::default();
    cfg.upsert_provider(make_provider("multi", &["m"], &["k1", "k2"], true));
    cfg.upsert_provider(make_provider("solo", &["m"], &["only_key"], true));

    let grp = RoutingGroup {
        id: "res_grp".into(),
        name: "res_grp".into(),
        strategy: RoutingStrategy::Rotate,
        sticky_mode: StickyMode::Auto,
        sticky_ttl_secs: 300,
        quota_reserve_pct: 20.0,
        members: vec![
            GroupMember {
                provider_id: "multi".into(),
                model_id: "m".into(),
                key_ref: Some("k1".into()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
            GroupMember {
                provider_id: "multi".into(),
                model_id: "m".into(),
                key_ref: Some("k2".into()),
                weight: 1,
                enabled: true,
                max_rpm: None,
                target_group: None,
            },
        ],
        ..RoutingGroup::default()
    };
    cfg.upsert_group(grp.clone());

    let engine = RouterEngine::new();
    let fp = "sess-reserve";
    let p1 = engine.plan_route(&cfg, "res_grp", Some(fp), now).expect("p1");
    let first_key = p1[0].member_key.clone();

    // First pin succeeds.
    engine.record_success(&p1[0], Some(&grp), Some(fp), 100, now);

    // Drop below quota_reserve_pct -> record_success unpins; record_cache_activity must NOT re-pin!
    engine.ingest_quota(make_signal(
        &first_key,
        "5h",
        10.0,
        Some(now + Duration::hours(2)),
        now,
    ));
    engine.record_success(&p1[0], Some(&grp), Some(fp), 100, now + Duration::seconds(1));
    engine.record_cache_activity_at(
        "res_grp",
        fp,
        "multi",
        &first_key,
        4096,
        4096,
        now + Duration::seconds(1),
    );
    // Also verify end-to-end on RouterEngine that reserve unpin was NOT undone by record_cache_activity.
    let p2 = engine
        .plan_route(&cfg, "res_grp", Some(fp), now + Duration::seconds(2))
        .expect("p2");
    assert_ne!(p2[0].member_key, first_key);
    assert!(!engine.recent_decisions(1)[0].sticky_hit);

    let mut cache_check = StickyCache::new();
    cache_check.put("res_grp", fp, &first_key, 300, now);
    cache_check.remove("res_grp", fp);
    cache_check.record_cache_activity(
        "res_grp",
        fp,
        "multi",
        &first_key,
        4096,
        4096,
        now + Duration::seconds(1),
    );
    assert!(cache_check.is_empty());

    // Single-key direct traffic must NOT write into StickyCache.
    let solo_plan = engine
        .plan_route(&cfg, "solo/m", Some("solo-fp"), now)
        .expect("solo");
    assert_eq!(solo_plan.len(), 1);
    engine.record_success(&solo_plan[0], None, Some("solo-fp"), 500, now);
    engine.record_cache_activity_at(
        "direct:solo:m",
        "solo-fp",
        "solo",
        &solo_plan[0].member_key,
        2048,
        2048,
        now,
    );
    let solo_plan_2 = engine
        .plan_route(&cfg, "solo/m", Some("solo-fp"), now + Duration::seconds(5))
        .expect("solo2");
    assert_eq!(solo_plan_2.len(), 1);
    assert!(!engine.recent_decisions(1)[0].sticky_hit);
}

#[test]
fn sticky_snapshot_roundtrip_drops_expired_caps_entries_and_tracks_dirty() {
    let now = base_time();
    let mut cache = StickyCache::new();
    assert!(!cache.is_dirty());

    // Mutations set dirty = true; clear_dirty resets it.
    cache.put_target(
        "coding",
        "fp_valid",
        "anthropic",
        "claude-sonnet",
        "anthropic:claude-sonnet:key:a1",
        600,
        now,
    );
    assert!(cache.is_dirty());
    cache.clear_dirty();
    assert!(!cache.is_dirty());

    cache.record_cache_activity(
        "coding",
        "fp_valid",
        "anthropic",
        "anthropic:claude-sonnet:key:a1",
        2048,
        1024,
        now + Duration::seconds(10),
    );
    assert!(cache.is_dirty());
    cache.clear_dirty();

    // No-op remove/purge/retain leave dirty = false.
    cache.remove("coding", "missing_fp");
    assert!(!cache.is_dirty());
    cache.purge_expired(now + Duration::seconds(20));
    assert!(!cache.is_dirty());
    cache.retain_scopes(|s| s == "coding", now + Duration::seconds(20));
    assert!(!cache.is_dirty());

    // Add a short-lived entry, clear dirty, then test eviction paths setting dirty = true.
    cache.put("coding", "fp_short", "anthropic:claude-sonnet:key:a2", 30, now);
    assert!(cache.is_dirty());
    cache.clear_dirty();

    // Lazy expiry in `get` sets dirty = true.
    assert_eq!(
        cache.get("coding", "fp_short", now + Duration::seconds(31)),
        None
    );
    assert!(cache.is_dirty());
    cache.clear_dirty();

    // `get_for_mode` expiry sets dirty = true.
    cache.put("coding", "fp_mode", "anthropic:claude-sonnet:key:a2", 40, now);
    cache.clear_dirty();
    assert_eq!(
        cache.get_for_mode(
            "coding",
            "fp_mode",
            StickyMode::On,
            40,
            |_| Some(WireProtocol::Anthropic),
            now + Duration::seconds(41)
        ),
        None
    );
    assert!(cache.is_dirty());
    cache.clear_dirty();

    // `purge_expired` and `retain_scopes` set dirty = true only when removing entries.
    cache.put("coding", "fp_exp", "m", 10, now);
    cache.clear_dirty();
    cache.purge_expired(now + Duration::seconds(11));
    assert!(cache.is_dirty());
    cache.clear_dirty();

    cache.put("other_scope", "fp_other", "m", 500, now);
    cache.clear_dirty();
    cache.retain_scopes(|s| s == "coding", now + Duration::seconds(15));
    assert!(cache.is_dirty());
    cache.clear_dirty();

    // Export snapshot preserves cache_worth_tokens, provider_id, model_id, last_activity_at.
    let mut exported = cache.export_snapshot(now + Duration::seconds(15));
    assert_eq!(exported.len(), 1);
    assert_eq!(exported[0].scope_id, "coding");
    assert_eq!(exported[0].session_fingerprint, "fp_valid");
    assert_eq!(exported[0].member_key, "anthropic:claude-sonnet:key:a1");
    assert_eq!(exported[0].provider_id.as_deref(), Some("anthropic"));
    assert_eq!(exported[0].model_id.as_deref(), Some("claude-sonnet"));
    assert_eq!(exported[0].cache_worth_tokens, Some(3072));
    assert_eq!(exported[0].last_activity_at, now + Duration::seconds(10));

    // Include an expired entry in imported payload -> must be dropped and dirty must be false.
    exported.push(StickySnapshotEntry {
        scope_id: "coding".to_string(),
        session_fingerprint: "fp_expired".to_string(),
        member_key: "openai:gpt-4o:key:oai".to_string(),
        expires_at: now + Duration::seconds(5),
        last_activity_at: now,
        provider_id: Some("openai".to_string()),
        model_id: Some("gpt-4o".to_string()),
        cache_worth_tokens: None,
    });

    let mut restored = StickyCache::new();
    restored.put("dirty_before_import", "fp", "m", 60, now);
    assert!(restored.is_dirty());
    restored.import_snapshot(exported, now + Duration::seconds(15));
    assert!(
        !restored.is_dirty(),
        "import_snapshot must leave dirty = false"
    );
    assert_eq!(restored.len(), 1);
    assert_eq!(
        restored.get("coding", "fp_valid", now + Duration::seconds(15)),
        Some("anthropic:claude-sonnet:key:a1".to_string())
    );
    let re_exported = restored.export_snapshot(now + Duration::seconds(15));
    assert_eq!(re_exported[0].cache_worth_tokens, Some(3072));
    assert_eq!(re_exported[0].provider_id.as_deref(), Some("anthropic"));
    assert_eq!(re_exported[0].model_id.as_deref(), Some("claude-sonnet"));

    // Cap enforcement on import_snapshot (> MAX_STICKY_ENTRIES).
    let mut overflow = Vec::with_capacity(MAX_STICKY_ENTRIES + 50);
    for i in 0..(MAX_STICKY_ENTRIES + 50) {
        overflow.push(StickySnapshotEntry {
            scope_id: "coding".to_string(),
            session_fingerprint: format!("fp_{i:05}"),
            member_key: "anthropic:claude-sonnet:key:a1".to_string(),
            expires_at: now + Duration::seconds(100 + i as i64),
            last_activity_at: now + Duration::seconds(i as i64),
            provider_id: Some("anthropic".to_string()),
            model_id: Some("claude-sonnet".to_string()),
            cache_worth_tokens: Some(2048),
        });
    }
    restored.import_snapshot(overflow, now);
    assert_eq!(restored.len(), MAX_STICKY_ENTRIES);
    assert!(!restored.is_dirty());
    // Oldest expiring entries (0..50) were dropped; freshest remain.
    assert_eq!(restored.get("coding", "fp_00000", now), None);
    assert!(restored.get("coding", &format!("fp_{:05}", MAX_STICKY_ENTRIES + 49), now).is_some());
}

#[test]
fn router_engine_sticky_snapshot_survives_restart() {
    let now = base_time();
    let cfg = sample_config();
    let group = cfg.find_group("coding").unwrap().clone();
    let fp = "restart-session-fp";

    let engine1 = RouterEngine::new();
    assert!(!engine1.is_sticky_dirty());
    let plan1 = engine1
        .plan_route(&cfg, "coding", Some(fp), now)
        .expect("plan1");
    let chosen = plan1[0].clone();
    engine1.record_success(&chosen, Some(&group), Some(fp), 120, now);
    engine1.record_cache_activity_at(
        "coding",
        fp,
        &chosen.provider_id,
        &chosen.member_key,
        4096,
        1024,
        now + Duration::seconds(5),
    );
    assert!(engine1.is_sticky_dirty());

    let snapshot = engine1.export_sticky_snapshot(now + Duration::seconds(5));
    assert_eq!(snapshot.len(), 1);
    engine1.mark_sticky_clean();
    assert!(!engine1.is_sticky_dirty());

    // Simulate restart into a brand-new RouterEngine where member 0 is cooling or rotated.
    let engine2 = RouterEngine::new();
    engine2.import_sticky_snapshot(snapshot, now + Duration::seconds(10));
    assert!(!engine2.is_sticky_dirty());

    // Put a second member in coding on Rotate and verify sticky hit survives restart.
    let mut rotate_cfg = cfg.clone();
    rotate_cfg.find_group_mut("coding").unwrap().strategy = RoutingStrategy::Rotate;
    // Advance cursor once without session so member[0] wouldn't naturally be first.
    let _ = engine2
        .plan_route(&rotate_cfg, "coding", None, now + Duration::seconds(11))
        .expect("advance rr");

    let plan2 = engine2
        .plan_route(&rotate_cfg, "coding", Some(fp), now + Duration::seconds(12))
        .expect("plan2");
    assert_eq!(plan2[0].member_key, chosen.member_key);
    assert!(engine2.recent_decisions(1)[0].sticky_hit);
}

#[test]
fn sticky_import_snapshot_clamps_skewed_future_timestamps_and_marks_dirty() {
    let now = base_time();
    let max_ttl = Duration::seconds(pica_router::sticky::MAX_STICKY_TTL_SECS as i64);

    let skewed = StickySnapshotEntry {
        scope_id: "coding".to_string(),
        session_fingerprint: "fp_skewed".to_string(),
        member_key: "anthropic:claude-sonnet:key:a1".to_string(),
        expires_at: now + Duration::days(365),
        last_activity_at: now + Duration::hours(48),
        provider_id: Some("anthropic".to_string()),
        model_id: Some("claude-sonnet".to_string()),
        cache_worth_tokens: Some(4096),
    };
    let normal = StickySnapshotEntry {
        scope_id: "coding".to_string(),
        session_fingerprint: "fp_normal".to_string(),
        member_key: "openai:gpt-4o:key:oai".to_string(),
        expires_at: now + Duration::minutes(15),
        last_activity_at: now - Duration::minutes(2),
        provider_id: Some("openai".to_string()),
        model_id: Some("gpt-4o".to_string()),
        cache_worth_tokens: Some(2048),
    };

    let mut cache = StickyCache::new();
    cache.import_snapshot(vec![skewed, normal.clone()], now);
    assert!(!cache.is_dirty());

    let exported = cache.export_snapshot(now);
    assert_eq!(exported.len(), 2);

    let restored_normal = exported
        .iter()
        .find(|e| e.session_fingerprint == "fp_normal")
        .expect("normal entry");
    assert_eq!(restored_normal.expires_at, normal.expires_at);
    assert_eq!(restored_normal.last_activity_at, normal.last_activity_at);

    let restored_skewed = exported
        .iter()
        .find(|e| e.session_fingerprint == "fp_skewed")
        .expect("skewed entry");
    assert_eq!(
        restored_skewed.expires_at,
        now + max_ttl,
        "expires_at must be clamped to now + MAX_STICKY_TTL_SECS"
    );
    assert_eq!(
        restored_skewed.last_activity_at, now,
        "future last_activity_at must be clamped to now"
    );

    // Verify StickyCache::mark_dirty and RouterEngine::mark_sticky_dirty restore dirty flag.
    cache.mark_dirty();
    assert!(cache.is_dirty());
    cache.clear_dirty();
    assert!(!cache.is_dirty());

    let engine = RouterEngine::new();
    assert!(!engine.is_sticky_dirty());
    engine.mark_sticky_dirty();
    assert!(engine.is_sticky_dirty());
    engine.mark_sticky_clean();
    assert!(!engine.is_sticky_dirty());
}
