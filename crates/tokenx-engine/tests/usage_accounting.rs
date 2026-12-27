use std::{collections::HashMap, path::Path, sync::Arc};

use serde_json::json;
use tokenx_engine::pricing::{
    ModelPricing, PricingDiagnosticKind, PricingService, ResolvedPricingSnapshot,
};
use tokenx_engine::{
    AcquisitionConfig, AcquisitionEngine, CalendarContext, ClientId, ClientSelection,
    ClientUniverse, DateRange, Generation, GroupBy, PricingContext,
};

fn acquire(home: &Path, client: ClientId, key: &str, row: ModelPricing) -> Generation {
    acquire_range(home, client, key, row, DateRange::none(), "UTC")
}

fn acquire_range(
    home: &Path,
    client: ClientId,
    key: &str,
    row: ModelPricing,
    dates: DateRange,
    zone: &str,
) -> Generation {
    let pricing = Arc::new(ResolvedPricingSnapshot::explicit(
        PricingContext::explicit_with_catalog("none", "accounting-test"),
        Some(Arc::new(PricingService::new(
            HashMap::from([(key.into(), row)]),
            HashMap::new(),
        ))),
        vec![],
    ));
    let config = AcquisitionConfig::new(
        home.to_owned(),
        dates,
        ClientUniverse::new([client]).unwrap(),
        Default::default(),
        CalendarContext::explicit(zone).unwrap(),
        pricing.context().clone(),
    )
    .unwrap();
    AcquisitionEngine::new(config, pricing, home.join("cache"))
        .unwrap()
        .acquire()
        .unwrap()
}

#[test]
fn codebuddy_normalizes_inclusive_cache_hits_before_caching_and_pricing() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(".codebuddy/projects/probe/session.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let rows = [("a", 3, 4), ("b", 10, 3)].map(|(id, input, hits)| {
        json!({"type":"message","role":"assistant","timestamp":1780000000100_i64,
            "sessionId":"session","providerData":{"model":"probe","messageId":id},
            "message":{"usage":{"input_tokens":input,"output_tokens":2,
                "total_tokens":input+2,"cache_read_input_tokens":hits}}})
        .to_string()
    });
    std::fs::write(path, rows.join("\n")).unwrap();
    let selection = ClientSelection::new([ClientId::CodeBuddy]).unwrap();
    for rate in [1.0, 2.0] {
        let generation = acquire(
            home.path(),
            ClientId::CodeBuddy,
            "probe",
            ModelPricing {
                input_cost_per_token: Some(0.0),
                output_cost_per_token: Some(0.0),
                cache_read_input_token_cost: Some(rate),
                ..Default::default()
            },
        );
        let report = generation
            .project_models(&selection, GroupBy::Model)
            .unwrap();
        let tokens = &report.models[0].tokens;
        assert_eq!((tokens.input, tokens.cache_read, tokens.output), (7, 6, 4));
        assert_eq!(report.total_tokens, 17);
        assert_eq!(report.total_cost, 6.0 * rate);
        assert_eq!(generation.health().rejected_records(), 0);
    }
}

#[test]
fn amp_pricing_errors_cannot_promote_a_superseded_snapshot() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".local/share/amp/threads");
    std::fs::create_dir_all(&root).unwrap();
    for (name, input) in [("old", 1), ("new", 2)] {
        let path = root.join(format!("T-{name}.json"));
        let event =
            json!({"timestamp":"2026-10-18T00:00:00Z","model":"probe","tokens":{"input":input}});
        std::fs::write(
            &path,
            json!({"id":"shared","usageLedger":{"events":[event]}}).to_string(),
        )
        .unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(input))
            .unwrap();
    }
    for (rate, tokens, rejected) in [(f64::MAX, 0, 1), (1.0, 2, 0)] {
        let generation = acquire(
            home.path(),
            ClientId::Amp,
            "probe",
            ModelPricing {
                input_cost_per_token: Some(rate),
                ..Default::default()
            },
        );
        let report = generation
            .project_models(&ClientSelection::all(generation.universe()), GroupBy::Model)
            .unwrap();
        assert_eq!(report.total_tokens, tokens);
        assert_eq!(generation.health().rejected_records(), rejected);
    }
}

#[test]
fn qwen_subset_accounting_survives_cached_inputs_and_generation_roundtrip() {
    let home = tempfile::tempdir().unwrap();
    let input = home.path().join(".qwen/projects/probe/chats/session.jsonl");
    std::fs::create_dir_all(input.parent().unwrap()).unwrap();
    std::fs::write(
        input,
        json!({"type":"assistant","model":"qwen3.5-plus",
        "timestamp":"2026-10-18T00:00:00Z","sessionId":"probe","usageMetadata":{
        "promptTokenCount":10000,"candidatesTokenCount":300,"totalTokenCount":10300,
        "cachedContentTokenCount":9000,"thoughtsTokenCount":120}})
        .to_string(),
    )
    .unwrap();
    for _ in 0..2 {
        let generation = acquire(
            home.path(),
            ClientId::Qwen,
            "qwen/qwen3.5-plus",
            ModelPricing {
                input_cost_per_token: Some(1e-6),
                output_cost_per_token: Some(2e-6),
                cache_read_input_token_cost: Some(1e-7),
                ..Default::default()
            },
        );
        let generation: Generation =
            bincode::deserialize(&bincode::serialize(&generation).unwrap()).unwrap();
        let models = generation
            .project_models(
                &ClientSelection::new([ClientId::Qwen]).unwrap(),
                GroupBy::Model,
            )
            .unwrap();
        assert_eq!(models.total_tokens, 10300);
        assert!((models.total_cost - 0.0025).abs() < 1e-12);
        assert_eq!(generation.health().rejected_records(), 0);
    }
}

#[test]
fn grok_multi_call_tier_ambiguity_keeps_tokens_and_diagnostics_across_caches() {
    let home = tempfile::tempdir().unwrap();
    let input = home
        .path()
        .join(".grok/sessions/project/session/updates.jsonl");
    std::fs::create_dir_all(input.parent().unwrap()).unwrap();
    std::fs::write(
        input,
        json!({"params":{"sessionId":"probe","modelId":"grok-4.5",
        "_meta":{"agentTimestampMs":1790900001000i64},"update":{"sessionUpdate":"turn_completed",
        "usage":{"inputTokens":372794,"outputTokens":8021,"cachedReadTokens":314112,
        "reasoningTokens":4144,"totalTokens":380815,"modelCalls":8}}}})
        .to_string(),
    )
    .unwrap();
    for _ in 0..2 {
        let generation = acquire(
            home.path(),
            ClientId::Grok,
            "xai/grok-4.5",
            ModelPricing {
                input_cost_per_token: Some(1e-6),
                output_cost_per_token: Some(2e-6),
                cache_read_input_token_cost: Some(1e-7),
                input_cost_per_token_above_200k_tokens: Some(2e-6),
                output_cost_per_token_above_200k_tokens: Some(4e-6),
                cache_read_input_token_cost_above_200k_tokens: Some(2e-7),
                ..Default::default()
            },
        );
        let generation: Generation =
            bincode::deserialize(&bincode::serialize(&generation).unwrap()).unwrap();
        let generation = generation.with_pricing_diagnostics(vec![]);
        let models = generation
            .project_models(
                &ClientSelection::new([ClientId::Grok]).unwrap(),
                GroupBy::Model,
            )
            .unwrap();
        assert_eq!(models.total_tokens, 380815);
        assert_eq!(models.total_cost, 0.0);
        assert_eq!(generation.health().rejected_records(), 0);
        assert!(generation
            .pricing_diagnostics()
            .iter()
            .any(|issue| issue.kind() == PricingDiagnosticKind::RequestTierUnavailable));
    }
}

#[test]
fn date_pricing_keeps_cross_midnight_dedup_and_runtime_rejections_on_warm_shards() {
    let home = tempfile::tempdir().unwrap();
    for (directory, timestamp, usage) in [
        (
            "sessions",
            "2026-07-02T06:59:59Z",
            json!({"output_tokens":2}),
        ),
        (
            "archived_sessions",
            "2026-07-02T07:00:00Z",
            json!({"input_tokens":3}),
        ),
    ] {
        let dir = home.path().join(".codex").join(directory);
        std::fs::create_dir_all(&dir).unwrap();
        let rows = [
            json!({"type":"session_meta","payload":{"id":"shared"}}),
            json!({"type":"token_usage_record","timestamp":timestamp,"payload":{
                "model":"gpt-5","response_id":"same","usage":usage}}),
            json!({"type":"event_msg","payload":{"type":"task_complete"}}),
        ];
        let mut file = String::new();
        for row in rows {
            file.push_str(&row.to_string());
            file.push('\n');
        }
        std::fs::write(dir.join("session.jsonl"), file).unwrap();
    }
    let date = jiff::civil::Date::new(2026, 7, 2).unwrap();
    let day = DateRange::bounded(Some(date), Some(date)).unwrap();
    let report = |dates, output_rate| {
        let generation = acquire_range(
            home.path(),
            ClientId::Codex,
            "gpt-5",
            ModelPricing {
                input_cost_per_token: Some(2.0),
                output_cost_per_token: Some(output_rate),
                ..Default::default()
            },
            dates,
            "America/Los_Angeles",
        );
        let models = generation
            .project_models(&ClientSelection::all(generation.universe()), GroupBy::Model)
            .unwrap();
        (
            models.total_tokens,
            models.total_cost,
            generation.health().clone(),
        )
    };

    // The original, just before local midnight, still owns the response.
    let (tokens, cost, health) = report(day.clone(), 1.0);
    assert_eq!((tokens, cost), (0, 0.0));
    assert!(health.complete());

    // Changing the range must recover the original source record from its shard.
    let (tokens, cost, health) = report(DateRange::none(), 1.0);
    assert_eq!((tokens, cost), (2, 2.0));
    assert!(health.complete());

    // If pricing rejects the original, the archived copy can own this key.
    let (tokens, cost, health) = report(day.clone(), f64::MAX);
    assert_eq!((tokens, cost), (3, 6.0));
    assert_eq!(health.rejected_records(), 1);
    assert_eq!(
        health.issues[0].issue.as_str(),
        "pricing-computation-failed"
    );

    let (tokens, cost, health) = report(day, 1.0);
    assert_eq!((tokens, cost), (0, 0.0));
    assert!(health.complete());
}
