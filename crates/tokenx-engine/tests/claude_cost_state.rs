use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::{json, Value};
use tokenx_engine::pricing::{
    ModelPricing, PricingDiagnosticKind, PricingService, ResolvedPricingSnapshot,
};
use tokenx_engine::scanner::ScannerSettings;
use tokenx_engine::{
    AcquisitionConfig, AcquisitionEngine, CalendarContext, ClientId, ClientSelection,
    ClientUniverse, DateRange, Generation, GroupBy, ModelMappings, PricingContext,
};

fn write(path: &Path, rows: &[Value]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        rows.iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
}

fn model_usage(input: i64, output: i64, read: i64, write: i64) -> Value {
    json!({"inputTokens": input, "outputTokens": output,
        "thinkingTokens": output, "cacheReadInputTokens": read,
        "cacheCreationInputTokens": write, "costUSD": 12345})
}

fn snapshot(models: Value) -> Value {
    json!({"type": "cost-state", "sessionId": "session",
        "startTime": 1791532800000_i64, "modelUsage": models})
}

fn acquire(home: &Path, cache: &Path, rate: f64, mappings: ModelMappings) -> Generation {
    acquire_range(home, cache, rate, mappings, DateRange::none())
}

fn acquire_range(
    home: &Path,
    cache: &Path,
    rate: f64,
    mappings: ModelMappings,
    dates: DateRange,
) -> Generation {
    let service = PricingService::new(
        ["claude-haiku-5.5", "claude-opus-5"]
            .into_iter()
            .map(|model| {
                (
                    model.into(),
                    ModelPricing {
                        input_cost_per_token: Some(rate),
                        output_cost_per_token: Some(2.0 * rate),
                        cache_read_input_token_cost: Some(0.1 * rate),
                        cache_creation_input_token_cost: Some(1.25 * rate),
                        cache_creation_input_token_cost_above_1hr: Some(2.0 * rate),
                        ..Default::default()
                    },
                )
            })
            .collect(),
        HashMap::new(),
    );
    let pricing = Arc::new(ResolvedPricingSnapshot::explicit(
        PricingContext::explicit_with_catalog("test", format!("rate-{rate}")),
        Some(Arc::new(service)),
        Vec::new(),
    ));
    let config = AcquisitionConfig::new(
        home.to_owned(),
        dates,
        ClientUniverse::new([ClientId::Claude]).unwrap(),
        ScannerSettings::default(),
        CalendarContext::explicit("UTC").unwrap(),
        pricing.context().clone(),
    )
    .unwrap()
    .with_model_mappings(mappings);
    AcquisitionEngine::new(config, pricing, cache.to_owned())
        .unwrap()
        .acquire()
        .unwrap()
}

fn models(generation: &Generation) -> tokenx_engine::ModelProjection {
    generation
        .project_models(
            &ClientSelection::new([ClientId::Claude]).unwrap(),
            GroupBy::Model,
        )
        .unwrap()
}

#[test]
fn haiku_recorded_cost_only_fills_ambiguous_usage_after_dedup_and_date_filtering() {
    let home = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let root = home.path().join(".claude/transcripts");
    let mut usage = model_usage(150_000, 0, 0, 0);
    usage["costUSD"] = json!(50.0);
    let state = snapshot(json!({"claude-haiku-5-5": usage}));
    let detail = json!({"type":"assistant","sessionId":"session","requestId":"req",
        "timestamp":"2026-10-10T10:00:00Z","message":{
        "id":"message","model":"claude-haiku-5.5","usage":{"input_tokens":10}}});
    let path = root.join("session.jsonl");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(&path, format!("{state}\n")).unwrap();
    let run = |rate, dates| {
        acquire_range(
            home.path(),
            cache.path(),
            rate,
            ModelMappings::default(),
            dates,
        )
    };
    for _ in 0..2 {
        let generation = run(1.0, DateRange::none());
        let report = models(&generation);
        assert_eq!((report.total_tokens, report.total_cost), (150_000, 50.0));
        assert!(generation.pricing_diagnostics().is_empty());
        assert!(report.cost_provenance.complete);
        let origin = report.cost_provenance.sources.first().unwrap();
        assert_eq!(origin.source.as_ref(), "ClaudeCostState");
        assert_eq!(origin.matched_key.as_ref(), "claude-haiku-5-5");
    }
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(file, "{detail}").unwrap();
    drop(file);
    write(&root.join("mirror.jsonl"), &[state, detail]);
    let day = |d| {
        let date = jiff::civil::Date::new(2026, 10, d).unwrap();
        DateRange::bounded(Some(date), Some(date)).unwrap()
    };
    for rate in [1.0, 2.0] {
        let all = run(rate, DateRange::none());
        let report = models(&all);
        assert_eq!((report.total_tokens, report.total_cost), (150_000, 50.0));
        assert!(report.cost_provenance.complete);
        assert_eq!(report.cost_provenance.sources.len(), 2);
        assert!(all.pricing_diagnostics().is_empty());
        let residual = models(&run(rate, day(9)));
        let billed = models(&run(rate, day(10)));
        assert_eq!(
            (residual.total_tokens, residual.total_cost),
            (149_990, 50.0 - 10.0 * rate)
        );
        assert_eq!((billed.total_tokens, billed.total_cost), (10, 10.0 * rate));
    }
    let inconsistent = run(6.0, DateRange::none());
    assert_eq!(models(&inconsistent).total_cost, 60.0);
    assert_eq!(
        inconsistent.pricing_diagnostics()[0].kind(),
        PricingDiagnosticKind::RequestTierUnavailable
    );
}

#[test]
fn haiku_requires_a_single_snapshot_covering_all_merged_buckets() {
    let home = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let root = home.path().join(".claude/transcripts");
    let save = |name: &str, input, read, amount| {
        let mut usage = model_usage(input, 0, read, 0);
        usage["costUSD"] = json!(amount);
        write(
            &root.join(name),
            &[snapshot(json!({"claude-haiku-5-5": usage}))],
        );
    };
    let run = || acquire(home.path(), cache.path(), 1.0, ModelMappings::default());
    save("a.jsonl", 90_000, 0, 1.0);
    save("b.jsonl", 80_000, 20_000, 2.0);
    let merged = run();
    assert_eq!(models(&merged).total_tokens, 110_000);
    assert_eq!(models(&merged).total_cost, 0.0);
    assert_eq!(
        merged.pricing_diagnostics()[0].kind(),
        PricingDiagnosticKind::RequestTierUnavailable
    );
    save("c.jsonl", 90_000, 20_000, 2.5);
    let covered = run();
    assert_eq!(models(&covered).total_tokens, 110_000);
    assert_eq!(models(&covered).total_cost, 2.5);
    assert!(covered.pricing_diagnostics().is_empty());
}

#[test]
fn haiku_missing_invalid_and_conflicting_amounts_keep_the_tier_diagnostic() {
    let home = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let root = home.path().join(".claude/transcripts");
    let run = || acquire(home.path(), cache.path(), 1.0, ModelMappings::default());
    let check = || {
        let generation = run();
        let report = models(&generation);
        assert_eq!((report.total_tokens, report.total_cost), (100_001, 0.0));
        assert!(!report.cost_provenance.complete);
        assert_eq!(
            generation.pricing_diagnostics()[0].kind(),
            PricingDiagnosticKind::RequestTierUnavailable
        );
    };
    let mut usage = model_usage(100_001, 0, 0, 0);
    usage.as_object_mut().unwrap().remove("costUSD");
    for fields in [
        json!({}),
        json!({"costUSD":-1}),
        json!({"costUSD":"bad"}),
        json!({"costUSD":1.5,"webSearchRequests":1}),
    ] {
        let mut model = usage.clone();
        model
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        write(
            &root.join("s.jsonl"),
            &[snapshot(json!({"claude-haiku-5-5":model}))],
        );
        check();
    }
    for (name, amount) in [("s.jsonl", 1.0), ("mirror.jsonl", 2.0)] {
        usage["costUSD"] = json!(amount);
        write(
            &root.join(name),
            &[snapshot(json!({"claude-haiku-5-5":usage}))],
        );
    }
    check();
}

#[test]
fn request_replay_and_tool_content_do_not_inflate_snapshot_usage_on_shard_hits() {
    let home = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let rows: Vec<Value> = include_str!("fixtures/claude_2_1_302.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    write(
        &home.path().join(".claude/projects/-project/session.jsonl"),
        &rows,
    );
    let run = || acquire(home.path(), cache.path(), 1.0, ModelMappings::default());
    let cold = run();
    let warm = run();
    assert_eq!(models(&cold).total_tokens, 211);
    assert_eq!(models(&warm), models(&cold));
    assert_eq!(cold.health().rejected_records(), 0);
    assert_eq!(cold.sessions()[0].message_count, 1);
    assert_eq!(cold.sessions()[0].turn_count, 1);
}

#[test]
fn cost_state_reconciles_subagents_mirrors_cached_inputs_and_repricing() {
    let home = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let project = home.path().join(".claude/projects/-project");
    let state = snapshot(json!({"claude-haiku-5-5[1m]": model_usage(100, 20, 100, 40)}));
    write(
        &project.join("session.jsonl"),
        &[
            json!({"type": "system", "cwd": "/project"}),
            state.clone(),
            state.clone(),
        ],
    );
    write(
        &home.path().join(".claude/transcripts/session.jsonl"),
        &[state],
    );
    let run = |rate| acquire(home.path(), cache.path(), rate, ModelMappings::default());
    let cold = run(1.0);
    assert_eq!(models(&cold).models.len(), 1);
    assert_eq!(models(&cold).total_tokens, 260);
    assert_eq!(models(&cold).total_cost, 200.0);
    assert_eq!(cold.sessions()[0].message_count, 0);
    assert_eq!(cold.sessions()[0].turn_count, 0);
    assert_eq!(models(&run(1.0)), models(&cold));

    let child = json!({"type": "assistant", "cwd": "/project",
        "isSidechain": true, "sessionId": "session", "agentId": "worker",
        "timestamp": "2026-10-09T10:00:00Z", "requestId": "request",
        "message": {"id": "message", "model": "claude-haiku-5.5", "usage": {
            "input_tokens": 20, "output_tokens": 5, "cache_read_input_tokens": 30,
            "cache_creation_input_tokens": 10,
            "cache_creation": {"ephemeral_1h_input_tokens": 10}
        }}
    });
    let child_path = project.join("session/subagents/agent-worker.jsonl");
    write(&child_path, &[child.clone(), child.clone()]);
    std::fs::write(
        child_path.with_extension("meta.json"),
        r#"{"agentType":"explore"}"#,
    )
    .unwrap();
    let mirror = home.path().join(".claude/transcripts/agent-worker.jsonl");
    write(&mirror, &[child]);
    std::fs::write(
        mirror.with_extension("meta.json"),
        r#"{"agentType":"explore"}"#,
    )
    .unwrap();

    // Existing snapshot shards combine with new detailed inputs; their tokens
    // remain unchanged, while the newly observed one-hour split refines cost.
    let mixed = run(1.0);
    assert_eq!(mixed.health().rejected_records(), 0);
    assert_eq!(models(&mixed).total_tokens, 260);
    assert_eq!(models(&mixed).total_cost, 207.5);
    assert_eq!(mixed.sessions()[0].message_count, 1);
    assert_eq!(mixed.sessions()[0].turn_count, 0);
    assert_eq!(models(&run(1.0)), models(&mixed));
    assert_eq!(models(&run(2.0)).total_cost, 415.0);
    let rebuilt_cache = tempfile::tempdir().unwrap();
    let rebuilt = acquire(
        home.path(),
        rebuilt_cache.path(),
        1.0,
        ModelMappings::default(),
    );
    assert_eq!(models(&rebuilt), models(&mixed));
}

#[test]
fn cost_state_reconciles_source_models_before_user_mappings() {
    let home = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    write(
        &home.path().join(".claude/transcripts/session.jsonl"),
        &[
            json!({"type": "assistant", "timestamp": "2026-10-09T10:00:00Z",
            "message": {"model": "claude-haiku-4-5-20251001", "usage": {
                "input_tokens": 500, "output_tokens": 100
            }}}),
            snapshot(json!({
                "claude-haiku-4-5-20251001": model_usage(500, 100, 0, 0),
                "claude-haiku-5-5": model_usage(100, 20, 0, 0),
                "claude-haiku-5-5[1m]": model_usage(200, 40, 0, 0)
            })),
        ],
    );
    let normal = acquire(home.path(), cache.path(), 1.0, ModelMappings::default());
    let projected = models(&normal);
    assert_eq!(projected.models.len(), 2);
    assert_eq!(projected.total_tokens, 960);
    let haiku = projected
        .models
        .iter()
        .find(|row| row.model_id.as_ref() == "claude-haiku-5.5")
        .unwrap();
    assert_eq!(haiku.tokens.input, 300);
    assert_eq!(haiku.tokens.output, 60);
    let merged = acquire(
        home.path(),
        cache.path(),
        1.0,
        ModelMappings::from_toml("[[rules]]\npattern = 'claude-haiku-*'\nmodel = 'merged-haiku'")
            .unwrap(),
    );
    assert_eq!(models(&merged).models.len(), 1);
    assert_eq!(models(&merged).total_tokens, projected.total_tokens);
}

#[test]
fn opus_context_suffix_shares_identity_pricing_and_snapshot_totals() {
    let mut rows: Vec<_> = [
        ("base", "claude-opus-5", 40),
        ("context", "claude-opus-5[1m]", 60),
    ]
    .into_iter()
    .map(|(id, model, input)| {
        json!({"type": "assistant", "sessionId": "session",
        "timestamp": "2026-10-09T10:00:00Z",
        "message": {"id": id, "model": model, "usage": {
            "input_tokens": input, "output_tokens": 10
        }}})
    })
    .collect();
    rows.push(snapshot(
        json!({"claude-opus-5[1m]": model_usage(300, 60, 0, 0)}),
    ));
    let home = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    write(
        &home.path().join(".claude/transcripts/session.jsonl"),
        &rows,
    );

    // Cold acquisition, cached input shards, and repricing use one identity.
    for rate in [1.0, 1.0, 2.0] {
        let generation = acquire(home.path(), cache.path(), rate, ModelMappings::default());
        let projected = models(&generation);
        assert_eq!(generation.health().rejected_records(), 0);
        assert_eq!(projected.models.len(), 1);
        assert_eq!(projected.models[0].model_id.as_ref(), "claude-opus-5");
        assert_eq!(projected.models[0].display_name.as_ref(), "claude-opus-5");
        assert_eq!(projected.models[0].tokens.input, 300);
        assert_eq!(projected.models[0].tokens.output, 60);
        assert_eq!(projected.total_tokens, 360);
        assert_eq!(projected.total_cost, 420.0 * rate);
        assert_eq!(generation.sessions().len(), 1);
        let session = &generation.sessions()[0];
        assert_eq!(session.models.len(), 1);
        assert!(session.models.contains("claude-opus-5"));
        assert_eq!(session.tokens.total(), 360);
        assert_eq!(session.cost, 420.0 * rate);
        assert_eq!(session.message_count, 2);
    }
}

#[test]
fn invalid_cost_state_model_keeps_healthy_siblings_and_reports_damage_on_cache_hits() {
    let home = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    write(
        &home.path().join(".claude/transcripts/session.jsonl"),
        &[snapshot(
            json!({"claude-haiku-5-5": model_usage(100, 20, 0, 0),
                "negative": model_usage(-1, 5, 0, 0),
                "overflow": model_usage(i64::MAX, 5, 0, 0),
                "malformed": {"inputTokens": "bad"},
                "": model_usage(1, 5, 0, 0)
            }),
        )],
    );
    for _ in 0..2 {
        let generation = acquire(home.path(), cache.path(), 1.0, ModelMappings::default());
        assert_eq!(generation.health().rejected_records(), 4);
        assert_eq!(models(&generation).total_tokens, 120);
        assert_eq!(models(&generation).models.len(), 1);
    }
}

#[test]
fn invalid_last_cost_state_does_not_restore_an_older_snapshot() {
    for (field, value) in [
        ("startTime", json!(0)),
        ("startTime", json!("bad")),
        ("sessionId", json!("")),
        ("sessionId", json!(123)),
        ("modelUsage", Value::Null),
    ] {
        let home = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let state = snapshot(json!({"claude-haiku-5-5": model_usage(100, 20, 0, 0)}));
        let mut invalid = state.clone();
        invalid[field] = value;
        write(
            &home.path().join(".claude/transcripts/session.jsonl"),
            &[
                state,
                invalid,
                json!({"type":"assistant", "timestamp":"2026-10-09T10:00:00Z",
                "message":{"model":"claude-haiku-4.5", "usage":{"input_tokens":10}}}),
            ],
        );
        let generation = acquire(home.path(), cache.path(), 1.0, ModelMappings::default());
        assert_eq!(generation.health().rejected_records(), 1, "{field}");
        assert_eq!(models(&generation).total_tokens, 10);
        assert_eq!(
            models(&generation).models[0].model_id.as_ref(),
            "claude-haiku-4.5"
        );
    }
}

#[test]
fn cost_state_matches_source_session_id_in_renamed_transcripts() {
    let home = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    write(
        &home.path().join(".claude/transcripts/exported-copy.jsonl"),
        &[
            json!({"type":"assistant", "sessionId":"session",
                "timestamp":"2026-10-09T10:00:00Z",
                "message":{"id":"message", "model":"claude-haiku-5-5",
                    "usage":{"input_tokens":100, "output_tokens":20}}}),
            snapshot(json!({"claude-haiku-5-5": model_usage(120, 25, 0, 0)})),
        ],
    );
    for _ in 0..2 {
        let generation = acquire(home.path(), cache.path(), 1.0, ModelMappings::default());
        assert_eq!(generation.health().rejected_records(), 0);
        assert_eq!(models(&generation).total_tokens, 145);
    }
}
