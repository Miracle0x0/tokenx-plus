mod common;

use assert_cmd::cargo::cargo_bin_cmd;
use assert_cmd::Command;
use common::{prime_override_pricing_cache, prime_pricing_cache};
use predicates::prelude::*;
use rusqlite::Connection;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

// ── Fixture helpers ────────────────────────────────────────────────────────

fn create_opencode_sqlite_at(db_path: &Path) -> Connection {
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL);
         CREATE TABLE message (
             id TEXT PRIMARY KEY,
             session_id TEXT NOT NULL,
             data TEXT NOT NULL
         );",
    )
    .unwrap();
    conn
}

fn insert_opencode_message(
    conn: &Connection,
    row_id: &str,
    session_id: &str,
    directory: &str,
    data: &str,
) {
    conn.execute(
        "INSERT OR IGNORE INTO session (id, directory) VALUES (?1, ?2)",
        rusqlite::params![session_id, directory],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message (id, session_id, data) VALUES (?1, ?2, ?3)",
        rusqlite::params![row_id, session_id, data],
    )
    .unwrap();
}

/// Create a temporary directory with minimal OpenCode fixture data.
///
/// Layout: `<tmp>/.local/share/opencode/opencode.db`, containing three current
/// schema message rows across two sessions.
fn create_temp_fixture_dir_with_pricing_cache(with_pricing_cache: bool) -> TempDir {
    let tmp = TempDir::new().expect("failed to create temp dir");
    let base = tmp.path();
    if with_pricing_cache {
        prime_pricing_cache(base);
    }

    let conn = create_opencode_sqlite_at(&base.join(".local/share/opencode/opencode.db"));

    // 2024-06-15 12:00:00 UTC = 1718452800000 ms
    let msg_a = r#"{
        "id": "msg_a",
        "sessionID": "session1",
        "role": "assistant",
        "modelID": "claude-sonnet-4-20250514",
        "providerID": "anthropic",
        "cost": 0.05,
        "tokens": {
            "input": 1000,
            "output": 500,
            "reasoning": 0,
            "cache": { "read": 200, "write": 50 }
        },
        "time": { "created": 1718452800000.0, "completed": 1718452803500.0 }
    }"#;
    insert_opencode_message(&conn, "msg_a", "session1", "", msg_a);

    // Same session, a bit later on the same day
    let msg_b = r#"{
        "id": "msg_b",
        "sessionID": "session1",
        "role": "assistant",
        "modelID": "claude-sonnet-4-20250514",
        "providerID": "anthropic",
        "cost": 0.03,
        "tokens": {
            "input": 800,
            "output": 300,
            "reasoning": 0,
            "cache": { "read": 150, "write": 30 }
        },
        "time": { "created": 1718456400000.0, "completed": 1718456402560.0 }
    }"#;
    insert_opencode_message(&conn, "msg_b", "session1", "", msg_b);

    // Session 2: one message on 2025-01-10 using gpt-4o
    // 2025-01-10 12:00:00 UTC = 1736510400000 ms
    let msg_c = r#"{
        "id": "msg_c",
        "sessionID": "session2",
        "role": "assistant",
        "modelID": "gpt-4o",
        "providerID": "openai",
        "cost": 0.02,
        "tokens": {
            "input": 600,
            "output": 200,
            "reasoning": 0,
            "cache": { "read": 100, "write": 20 }
        },
        "time": { "created": 1736510400000.0, "completed": 1736510400920.0 }
    }"#;
    insert_opencode_message(&conn, "msg_c", "session2", "", msg_c);

    tmp
}

fn create_temp_fixture_dir() -> TempDir {
    create_temp_fixture_dir_with_pricing_cache(true)
}

fn create_temp_fixture_dir_without_pricing_cache() -> TempDir {
    create_temp_fixture_dir_with_pricing_cache(false)
}

/// Create an empty fixture dir with no session data.
fn create_empty_fixture_dir() -> TempDir {
    let tmp = TempDir::new().expect("failed to create temp dir");
    let base = tmp.path();
    prime_pricing_cache(base);
    drop(create_opencode_sqlite_at(
        &base.join(".local/share/opencode/opencode.db"),
    ));
    tmp
}

fn create_qwen_workspace_fixture_dir() -> TempDir {
    let tmp = TempDir::new().expect("failed to create temp dir");
    let base = tmp.path();
    prime_pricing_cache(base);

    let session = base.join(".qwen/projects/demo-workspace/chats");
    fs::create_dir_all(&session).unwrap();

    let msg = r#"{"type":"assistant","model":"qwen3.5-plus","timestamp":"2026-02-23T14:24:56.857Z","sessionId":"demo-session","usageMetadata":{"promptTokenCount":12414,"candidatesTokenCount":76,"thoughtsTokenCount":39,"cachedContentTokenCount":0}}"#;
    fs::write(session.join("session-1.jsonl"), msg).unwrap();

    tmp
}

fn create_codex_fixture_dir() -> TempDir {
    let tmp = TempDir::new().expect("failed to create temp dir");
    let base = tmp.path();
    prime_pricing_cache(base);

    let sessions_dir = base.join(".codex/sessions");
    fs::create_dir_all(&sessions_dir).unwrap();
    fs::write(
        sessions_dir.join("session-1.jsonl"),
        concat!(
            r#"{"timestamp":"2026-01-01T00:00:00Z","type":"turn_context","payload":{"model":"gpt-4o-mini"}}"#,
            "\n",
            r#"{"timestamp":"2026-01-01T00:00:01Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":120,"cached_input_tokens":20,"output_tokens":30,"total_tokens":150},"last_token_usage":{"input_tokens":120,"cached_input_tokens":20,"output_tokens":30,"total_tokens":150}}}}"#,
            "\n"
        ),
    )
    .unwrap();

    tmp
}

fn create_codex_workspace_fixture_dir() -> TempDir {
    let tmp = TempDir::new().expect("failed to create temp dir");
    let base = tmp.path();
    prime_pricing_cache(base);

    let sessions_dir = base.join(".codex/sessions");
    fs::create_dir_all(&sessions_dir).unwrap();
    fs::write(
        sessions_dir.join("workspace-session.jsonl"),
        concat!(
            r#"{"timestamp":"2026-01-01T00:00:00Z","type":"session_meta","payload":{"source":"chat","cwd":"/Users/alice/codex-workspace"}}"#,
            "\n",
            r#"{"timestamp":"2026-01-01T00:00:00Z","type":"turn_context","payload":{"model":"gpt-5.4"}}"#,
            "\n",
            r#"{"timestamp":"2026-01-01T00:00:01Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":120,"cached_input_tokens":20,"output_tokens":30,"total_tokens":150},"last_token_usage":{"input_tokens":120,"cached_input_tokens":20,"output_tokens":30,"total_tokens":150}}}}"#,
            "\n"
        ),
    )
    .unwrap();

    tmp
}

fn create_mixed_workspace_fixture_dir() -> TempDir {
    let tmp = TempDir::new().expect("failed to create temp dir");
    let base = tmp.path();
    prime_pricing_cache(base);

    let workspace = "/Users/alice/shared-workspace";

    let claude_session = base
        .join(".claude")
        .join("projects")
        .join("-Users-alice-shared-workspace");
    fs::create_dir_all(&claude_session).unwrap();
    fs::write(
        claude_session.join("claude-session.jsonl"),
        format!(
            "{}\n",
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-01-01T00:00:01.000Z",
                "projectPath": workspace,
                "message": {
                    "model": "gpt-5.4",
                    "usage": {
                        "input_tokens": 10,
                        "output_tokens": 5
                    }
                }
            })
        ),
    )
    .unwrap();

    let codex_sessions = base.join(".codex/sessions");
    fs::create_dir_all(&codex_sessions).unwrap();
    fs::write(
        codex_sessions.join("codex-session.jsonl"),
        format!(
            "{}\n{}\n{}\n",
            serde_json::json!({
                "timestamp": "2026-01-01T00:00:00Z",
                "type": "session_meta",
                "payload": {
                    "source": "chat",
                    "cwd": workspace
                }
            }),
            serde_json::json!({
                "timestamp": "2026-01-01T00:00:01Z",
                "type": "turn_context",
                "payload": {
                    "model": "gpt-5.4"
                }
            }),
            serde_json::json!({
                "timestamp": "2026-01-01T00:00:02Z",
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "input_tokens": 20,
                            "cached_input_tokens": 0,
                            "output_tokens": 10,
                            "total_tokens": 30
                        },
                        "last_token_usage": {
                            "input_tokens": 20,
                            "cached_input_tokens": 0,
                            "output_tokens": 10,
                            "total_tokens": 30
                        }
                    }
                }
            })
        ),
    )
    .unwrap();

    let pi_sessions = base.join(".pi/agent/sessions");
    fs::create_dir_all(&pi_sessions).unwrap();
    fs::write(
        pi_sessions.join("pi-session.jsonl"),
        format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "session",
                "id": "pi-session",
                "timestamp": "2026-01-01T00:00:00.000Z",
                "cwd": workspace
            }),
            serde_json::json!({
                "type": "message",
                "id": "pi-msg",
                "parentId": null,
                "timestamp": "2026-01-01T00:00:03.000Z",
                "message": {
                    "role": "assistant",
                    "model": "gpt-5.4",
                    "provider": "openai",
                    "usage": {
                        "input": 30,
                        "output": 15,
                        "cacheRead": 0,
                        "cacheWrite": 0,
                        "totalTokens": 45
                    }
                }
            })
        ),
    )
    .unwrap();

    let omp_sessions = base.join(".omp/agent/sessions");
    fs::create_dir_all(&omp_sessions).unwrap();
    fs::write(
        omp_sessions.join("omp-session.jsonl"),
        format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "session",
                "id": "omp-session",
                "timestamp": "2026-01-01T00:00:00.000Z",
                "cwd": workspace
            }),
            serde_json::json!({
                "type": "message",
                "id": "omp-msg",
                "parentId": null,
                "timestamp": "2026-01-01T00:00:04.000Z",
                "message": {
                    "role": "assistant",
                    "model": "gpt-5.4",
                    "provider": "openai",
                    "usage": {
                        "input": 40,
                        "output": 20,
                        "cacheRead": 0,
                        "cacheWrite": 0,
                        "totalTokens": 60
                    }
                }
            })
        ),
    )
    .unwrap();

    tmp
}

fn create_opencode_workspace_fixture_dir() -> TempDir {
    let tmp = TempDir::new().expect("failed to create temp dir");
    let base = tmp.path();
    prime_pricing_cache(base);

    let conn = create_opencode_sqlite_at(&base.join(".local/share/opencode/opencode.db"));

    let msg = r#"{
        "id": "workspace_msg",
        "sessionID": "workspace-session",
        "role": "assistant",
        "modelID": "claude-sonnet-4-20250514",
        "providerID": "anthropic",
        "cost": 0.05,
        "tokens": {
            "input": 1000,
            "output": 500,
            "reasoning": 0,
            "cache": { "read": 200, "write": 50 }
        },
        "time": { "created": 1718452800000.0 }
    }"#;
    insert_opencode_message(
        &conn,
        "workspace_msg",
        "workspace-session",
        "/Users/alice/opencode-workspace",
        msg,
    );

    tmp
}

fn create_conflicting_opencode_fixture_dir() -> TempDir {
    let tmp = TempDir::new().expect("failed to create temp dir");
    let base = tmp.path();
    prime_pricing_cache(base);

    let conn = create_opencode_sqlite_at(&base.join(".local/share/opencode/opencode.db"));

    let msg = r#"{
        "id": "conflict_msg",
        "sessionID": "conflicting-session",
        "role": "assistant",
        "modelID": "gemini-2.5-pro",
        "providerID": "google",
        "cost": 0.11,
        "tokens": {
            "input": 111,
            "output": 222,
            "reasoning": 0,
            "cache": { "read": 0, "write": 0 }
        },
        "time": { "created": 1736510400000.0 }
    }"#;
    insert_opencode_message(&conn, "conflict_msg", "conflicting-session", "", msg);

    tmp
}

fn create_conflicting_codex_fixture_dir() -> TempDir {
    let tmp = TempDir::new().expect("failed to create temp dir");
    let base = tmp.path();
    prime_pricing_cache(base);

    let sessions_dir = base.join(".codex/sessions");
    fs::create_dir_all(&sessions_dir).unwrap();
    fs::write(
        sessions_dir.join("conflicting-session.jsonl"),
        concat!(
            r#"{"timestamp":"2026-01-01T00:00:00Z","type":"turn_context","payload":{"model":"gpt-5"}}"#,
            "\n",
            r#"{"timestamp":"2026-01-01T00:00:01Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":900,"cached_input_tokens":90,"output_tokens":45,"total_tokens":945},"last_token_usage":{"input_tokens":900,"cached_input_tokens":90,"output_tokens":45,"total_tokens":945}}}}"#,
            "\n"
        ),
    )
    .unwrap();

    tmp
}

fn create_dsh_fixture_dir() -> TempDir {
    let tmp = TempDir::new().expect("failed to create temp dir");
    prime_pricing_cache(tmp.path());
    let sessions = tmp.path().join(".dsh/sessions/-tmp-dsh-workspace");

    let parent = sessions.join("parent-session/session.jsonl");
    fs::create_dir_all(parent.parent().unwrap()).unwrap();
    fs::write(
        parent,
        concat!(
            r#"{"type":"session","id":"parent-session","createdAt":1783352134832,"cwd":"/tmp/dsh-workspace"}"#,
            "\n",
            r#"{"type":"assistant/message","seq":39,"time":1785730448979,"data":{"turn":1,"message":{"id":"parent-call","source":{"provider":"deepseek","model":"deepseek-reasoner"}},"usage":{"inputTokens":2885,"outputTokens":25,"reasoningTokens":23}}}"#,
            "\n"
        ),
    )
    .unwrap();

    let child = sessions.join("child-session/session.jsonl");
    fs::create_dir_all(child.parent().unwrap()).unwrap();
    fs::write(
        child,
        concat!(
            r#"{"type":"session","id":"child-session","createdAt":1783352137161,"cwd":"/tmp/dsh-workspace","parentSession":"parent-session","seedLength":42}"#,
            "\n",
            r#"{"type":"assistant/message","seq":39,"time":1785730448979,"data":{"turn":1,"message":{"id":"parent-call","source":{"provider":"deepseek","model":"deepseek-reasoner"}},"usage":{"inputTokens":2885,"outputTokens":25,"reasoningTokens":23}}}"#,
            "\n",
            r#"{"type":"compaction/summary","seq":95,"time":1786358035000,"data":{"message":{"source":{"provider":"deepseek","model":"requested-alias","replayState":{"response":{"responseModel":"deepseek-reasoner"}}}},"usage":{"inputTokens":13,"outputTokens":17,"cacheReadTokens":7,"reasoningTokens":5}}}"#,
            "\n",
            r#"{"type":"assistant/message","seq":96,"time":1786358035361,"data":{"turn":2,"message":{"id":"child-call","source":{"provider":"deepseek","model":"deepseek-reasoner"}},"usage":{"inputTokens":97,"outputTokens":39,"cacheReadTokens":2816,"reasoningTokens":34}}}"#,
            "\n"
        ),
    )
    .unwrap();

    tmp
}

/// Build a Command pointing HOME at the given temp dir and hermetic scan env.
fn cmd_with_home(tmp: &Path) -> Command {
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.args(["--language", "en"]);
    cmd.env("HOME", tmp)
        .env_remove("TOKENX_CONFIG_DIR")
        .env_remove("DSH_HOME")
        .env_remove("GEMINI_CLI_HOME")
        .env_remove("XDG_DATA_HOME");
    cmd
}

fn cmd_with_process_home(tmp: &Path) -> Command {
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.args(["--language", "en"]);
    cmd.env("HOME", tmp)
        .env_remove("DSH_HOME")
        .env_remove("GEMINI_CLI_HOME")
        .env_remove("XDG_DATA_HOME");
    cmd
}

fn offline_cmd_with_home(tmp: &Path) -> Command {
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.args(["--language", "en"]);
    // Pin HOME so Tokenx's `~/.tokenx` product root stays inside the fixture.
    cmd.env("HOME", tmp)
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .env_remove("TOKENX_CONFIG_DIR")
        .env_remove("DSH_HOME")
        .env_remove("GEMINI_CLI_HOME")
        .env_remove("XDG_DATA_HOME");
    cmd
}

fn model_rows(document: &serde_json::Value) -> &[serde_json::Value] {
    document["data"]["models"]
        .as_array()
        .expect("models JSON must contain data.models")
}

fn model_token_sum(document: &serde_json::Value, field: &str) -> u64 {
    model_rows(document)
        .iter()
        .map(|model| {
            model["tokens"][field].as_u64().unwrap_or_else(|| {
                panic!("model token field `{field}` must be an unsigned integer")
            })
        })
        .sum()
}

#[test]
fn model_mapping_template_is_optional_and_generated_in_the_product_root() {
    let home = TempDir::new().unwrap();
    let root = TempDir::new().unwrap();
    let path = root.path().join("model-mappings.toml");
    cmd_with_home(home.path())
        .env("TOKENX_CONFIG_DIR", root.path())
        .args(["config", "init-model-mappings", "--no-spinner"])
        .assert()
        .success();
    let content = fs::read_to_string(&path).unwrap();
    assert!(content.contains("# pattern = \"deepseek-v4.1-*\""));
    assert_eq!(
        tokenx_engine::ModelMappings::from_toml(&content).unwrap(),
        tokenx_engine::ModelMappings::default()
    );
    assert!(!home.path().join(".tokenx/model-mappings.toml").exists());
    cmd_with_home(home.path())
        .env("TOKENX_CONFIG_DIR", root.path())
        .args(["config", "init-model-mappings", "--no-spinner"])
        .assert()
        .failure();
    assert_eq!(fs::read_to_string(path).unwrap(), content);
}

#[test]
fn model_mapping_overrides_reprice_cached_raw_models_and_standalone_lookup() {
    let tmp = create_empty_fixture_dir();
    let conn = Connection::open(tmp.path().join(".local/share/opencode/opencode.db")).unwrap();
    for (index, model) in ["deepseek-v4.1-pro", "deepseek-v4.1-flash", "deepseek-flash"]
        .into_iter()
        .enumerate()
    {
        let id = format!("mapping-{index}");
        let message = serde_json::json!({
            "id": id, "sessionID": "mapping-session", "role": "assistant",
            "modelID": model, "providerID": "deepseek",
            "tokens": {"input": 100, "output": 10, "cache": {"read": 0, "write": 0}},
            "time": {"created": 1718452800000_i64 + index as i64 * 1000}
        });
        insert_opencode_message(&conn, &id, "mapping-session", "", &message.to_string());
    }
    drop(conn);
    fs::write(tmp.path().join(".tokenx/custom-pricing.json"), r#"{"models":{
        "deepseek-v4.1-flash":{"input_cost_per_million_tokens":1,"output_cost_per_million_tokens":2},
        "private-pro":{"input_cost_per_million_tokens":3,"output_cost_per_million_tokens":4},
        "gpt-5.6":{"input_cost_per_million_tokens":10,"output_cost_per_million_tokens":20},
        "gpt-5.6-sol":{"input_cost_per_million_tokens":100,"output_cost_per_million_tokens":200}
    }}"#).unwrap();
    let read_models = || {
        let output = offline_cmd_with_home(tmp.path())
            .args(["models", "--client", "opencode", "--json", "--no-spinner"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    let default = read_models();
    assert!(!tmp.path().join(".tokenx/model-mappings.toml").exists());
    assert_eq!(model_rows(&default).len(), 1);
    assert_eq!(model_rows(&default)[0]["modelId"], "deepseek-v4.1-flash");
    assert!((default["data"]["totals"]["cost"].as_f64().unwrap() - 0.00036).abs() < 1e-12);

    fs::write(
        tmp.path().join(".tokenx/model-mappings.toml"),
        r#"
        # An exact exception precedes the wildcard.
        [[rules]]
        pattern = "deepseek-v4.1-pro"
        model = "private-pro"
        [[rules]]
        pattern = "deepseek-*"
        model = "gpt-5.6"
    "#,
    )
    .unwrap();
    for _ in 0..2 {
        let mapped = read_models();
        assert_eq!(model_rows(&mapped).len(), 2);
        assert_eq!(mapped["data"]["totals"]["tokens"], 330);
        let row = model_rows(&mapped)
            .iter()
            .find(|row| row["modelId"] == "gpt-5.6")
            .unwrap();
        assert_eq!(row["displayName"], "gpt-5.6");
        assert_eq!(row["tokens"]["input"], 200);
        assert!((row["cost"].as_f64().unwrap() - 0.0024).abs() < 1e-12);
        assert!((mapped["data"]["totals"]["cost"].as_f64().unwrap() - 0.00274).abs() < 1e-12);
    }
    offline_cmd_with_home(tmp.path())
        .args([
            "pricing",
            "lookup",
            "deepseek-flash",
            "--pricing-source",
            "custom",
            "--json",
            "--no-spinner",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("gpt-5.6"))
        .stdout(predicate::str::contains("gpt-5.6-sol").not());
}

#[test]
fn claude_usage_merges_spellings_without_merging_versions_or_families() {
    let tmp = create_empty_fixture_dir();
    let project = tmp.path().join(".claude/projects/claude-versions");
    fs::create_dir_all(&project).unwrap();
    let records = [
        "claude-opus-5",
        "claude-opus-5-5",
        "claude-opus-5.5",
        "opus-5-5",
        "opus-5.5",
        "claude-opus-5-6",
        "claude-opus-5.6",
        "claude-sonnet-4-6",
        "claude-sonnet-4.6",
        "claude-haiku-4-5",
        "claude-haiku-4.5",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, model)| {
        serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-09-23T10:00:00Z",
            "requestId": format!("request-{index}"),
            "message": {
                "id": format!("message-{index}"),
                "model": model,
                "usage": {"input_tokens": 100, "output_tokens": 10}
            }
        })
        .to_string()
    })
    .collect::<Vec<_>>()
    .join("\n");
    fs::write(project.join("session.jsonl"), records).unwrap();
    fs::write(
        tmp.path().join(".tokenx/custom-pricing.json"),
        r#"{"models":{
            "claude-opus-5":{"input_cost_per_million_tokens":100,"output_cost_per_million_tokens":200},
            "claude-opus-5.5":{"input_cost_per_million_tokens":1,"output_cost_per_million_tokens":2},
            "claude-opus-5.6":{"input_cost_per_million_tokens":3,"output_cost_per_million_tokens":4},
            "claude-sonnet-4.6":{"input_cost_per_million_tokens":5,"output_cost_per_million_tokens":6},
            "claude-haiku-4.5":{"input_cost_per_million_tokens":7,"output_cost_per_million_tokens":8}
        }}"#,
    )
    .unwrap();

    for _ in 0..2 {
        let output = offline_cmd_with_home(tmp.path())
            .args([
                "models",
                "--client",
                "claude",
                "--since",
                "2026-09-23",
                "--until",
                "2026-09-23",
                "--json",
                "--no-spinner",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(model_rows(&document).len(), 5);
        assert_eq!(document["data"]["totals"]["tokens"], 1210);
        for (model, input, output, cost) in [
            ("claude-opus-5", 100, 10, 0.012),
            ("claude-opus-5.5", 400, 40, 0.00048),
            ("claude-opus-5.6", 200, 20, 0.00068),
            ("claude-sonnet-4.6", 200, 20, 0.00112),
            ("claude-haiku-4.5", 200, 20, 0.00156),
        ] {
            let row = model_rows(&document)
                .iter()
                .find(|row| row["modelId"] == model)
                .unwrap();
            assert_eq!(row["tokens"]["input"], input);
            assert_eq!(row["tokens"]["output"], output);
            assert!((row["cost"].as_f64().unwrap() - cost).abs() < 1e-12);
        }
    }
}

#[test]
fn invalid_model_mapping_file_fails_before_acquisition() {
    let tmp = create_empty_fixture_dir();
    let path = tmp.path().join(".tokenx/model-mappings.toml");
    for invalid in [
        "[[rules]",
        "include_default = false",
        "[[rules]]\npattern = '*'\nmodel = ''",
        "[[rules]]\npattern = '*'\nmodel = 'x'\npriority = 1",
    ] {
        fs::write(&path, invalid).unwrap();
        offline_cmd_with_home(tmp.path())
            .args(["models", "--client", "opencode", "--json", "--no-spinner"])
            .assert()
            .code(2)
            .stderr(predicate::str::contains("model-mappings.toml"));
    }
    assert!(!tmp.path().join(".tokenx/cache/shards").exists());
}

fn write_pricing_cache(base: &Path, timestamp: u64) {
    let litellm = serde_json::json!({
        "gpt-4o":{"input_cost_per_token":0.0000025,"output_cost_per_token":0.00001},
        "claude-sonnet-4":{"input_cost_per_token":0.000003,"output_cost_per_token":0.000015}
    });
    let dir = base.join(".tokenx/cache");
    for (name, payload) in [
        ("pricing-litellm.json", litellm),
        ("pricing-openrouter.json", serde_json::json!({})),
        ("pricing-models-dev.json", serde_json::json!({})),
    ] {
        let path = dir.join(name);
        tokenx_engine::pricing::cache::save_cache(&dir, name, &payload).unwrap();
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(timestamp))
            .unwrap();
    }
}

fn create_pricing_fixture_dir() -> TempDir {
    let tmp = TempDir::new().expect("failed to create temp dir");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time before unix epoch")
        .as_secs();
    write_pricing_cache(tmp.path(), now);
    tmp
}

fn write_fireworks_pricing_cache(base: &Path) {
    let litellm = serde_json::json!({
        "version": tokenx_engine::pricing::cache::CACHE_FORMAT_VERSION,
        "data": {
            "fireworks_ai/accounts/fireworks/models/deepseek-r1-0528-distill-qwen3-8b": {
                "input_cost_per_token": 0.0000002,
                "output_cost_per_token": 0.0000002
            }
        }
    });
    let openrouter = serde_json::json!({
        "version": tokenx_engine::pricing::cache::CACHE_FORMAT_VERSION,
        "data": {
            "deepseek/deepseek-v4-pro": {
                "input_cost_per_token": 0.000001,
                "output_cost_per_token": 0.000002,
                "time_period_prices": [
                    {
                        "utc_days": ["monday", "tuesday", "wednesday", "thursday", "friday"],
                        "utc_start": 0,
                        "utc_end": 100,
                        "input_cost_per_token": 0.0000005,
                        "output_cost_per_token": 0.000001
                    }
                ]
            }
        }
    });

    let dir = base.join(".tokenx/cache");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("pricing-litellm.json"),
        serde_json::to_vec(&litellm).unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("pricing-openrouter.json"),
        serde_json::to_vec(&openrouter).unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("pricing-models-dev.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": tokenx_engine::pricing::cache::CACHE_FORMAT_VERSION,
                "data": {}
        }))
        .unwrap(),
    )
    .unwrap();
}

fn write_settings_json(base: &Path, body: &str) {
    let path = settings_json_path(base);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn settings_json_path(base: &Path) -> std::path::PathBuf {
    base.join(".tokenx").join("settings.json")
}

// ── Existing tests ─────────────────────────────────────────────────────────

#[test]
fn test_help_command() {
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.args(["--language", "en", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("AI token usage analytics"));
}

#[test]
fn test_help_short_flag() {
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.args(["--language", "en", "-h"])
        .assert()
        .success()
        .stdout(predicate::str::contains("AI token usage analytics"));
}

#[test]
fn test_version_flag() {
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "tokenx {}",
            env!("CARGO_PKG_VERSION")
        )));
}

#[test]
fn test_models_command_help() {
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.args(["--language", "en", "models", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Show model usage"))
        .stdout(predicate::str::contains("--group-by <STRATEGY>"))
        .stdout(predicate::str::contains("default: model"))
        .stdout(predicate::str::contains("client,provider,model"))
        .stdout(predicate::str::contains("workspace,model"));
}

#[test]
fn test_pricing_command_help() {
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.args(["--language", "en", "pricing", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Query model pricing"))
        .stdout(predicate::str::contains("lookup"))
        .stdout(predicate::str::contains("overrides"));
}

#[test]
fn test_cache_prune_reports_empty_cache_stats() {
    let config_dir = TempDir::new().unwrap();
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.env("TOKENX_CONFIG_DIR", config_dir.path())
        .args(["--language", "en", "cache", "prune"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Input-record cache prune: scanned 0, removed 0, retained 0.",
        ));
}

#[test]
fn test_cache_prune_surfaces_unknown_shard_magic() {
    let config_dir = TempDir::new().unwrap();
    let shard = config_dir.path().join("cache/shards/ff/invalid.bin");
    fs::create_dir_all(shard.parent().unwrap()).unwrap();
    let mut bytes = 1_u64.to_le_bytes().to_vec();
    bytes.push(0xff);
    fs::write(&shard, bytes).unwrap();

    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.env("TOKENX_CONFIG_DIR", config_dir.path())
        .args(["--language", "en", "cache", "prune"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("has unrecognized magic"))
        .stderr(predicate::str::contains(shard.to_str().unwrap()));
}

#[test]
fn test_tui_command_help() {
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.args(["--language", "en", "tui", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Launch the interactive terminal interface",
        ));
}

#[test]
fn test_help_exposes_only_leaf_owned_options() {
    cargo_bin_cmd!("tokenx")
        .args(["--language", "en", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--json").not())
        .stdout(predicate::str::contains("--client").not())
        .stdout(predicate::str::contains("--group-by").not());

    cargo_bin_cmd!("tokenx")
        .args(["--language", "en", "models", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--json"))
        .stdout(predicate::str::contains("--client"))
        .stdout(predicate::str::contains("--group-by"));

    cargo_bin_cmd!("tokenx")
        .args(["--language", "en", "tui", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--tab"))
        .stdout(predicate::str::contains("--theme"))
        .stdout(predicate::str::contains("--no-spinner"))
        .stdout(predicate::str::contains("--json").not());
}

#[test]
fn test_zh_help_localizes_generated_labels() {
    cargo_bin_cmd!("tokenx")
        .args(["--language", "zh-CN", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("用法："))
        .stdout(predicate::str::contains("命令:"))
        .stdout(predicate::str::contains("选项:"))
        .stdout(predicate::str::contains("显示帮助"))
        .stdout(predicate::str::contains("Usage:").not())
        .stdout(predicate::str::contains("Commands:").not())
        .stdout(predicate::str::contains("Options:").not())
        .stdout(predicate::str::contains("Print help").not());
}

#[test]
fn test_zh_repeated_argument_error_is_localized() {
    cargo_bin_cmd!("tokenx")
        .args(["--language", "zh-CN", "--language", "zh-CN"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("错误："))
        .stderr(predicate::str::contains("不能重复使用"))
        .stderr(predicate::str::contains("用法："))
        .stderr(predicate::str::contains("如需更多信息，请尝试"))
        .stderr(predicate::str::contains("cannot be used multiple times").not());
}

#[test]
fn test_zh_invalid_value_error_is_localized() {
    cargo_bin_cmd!("tokenx")
        .args(["--language", "zh-CN", "models", "--group-by", "bogus"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("错误："))
        .stderr(predicate::str::contains("无效值"))
        .stderr(predicate::str::contains("对应于"))
        .stderr(predicate::str::contains("如需更多信息，请尝试"))
        .stderr(predicate::str::contains("invalid value").not());
}

#[test]
fn test_zh_missing_required_argument_error_is_localized() {
    cargo_bin_cmd!("tokenx")
        .args(["--language", "zh-CN", "pricing", "lookup"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("错误："))
        .stderr(predicate::str::contains("未提供以下必需参数"))
        .stderr(predicate::str::contains("用法："))
        .stderr(predicate::str::contains("如需更多信息，请尝试"));
}

#[test]
fn test_zh_missing_subcommand_help_is_localized() {
    cargo_bin_cmd!("tokenx")
        .args(["--language", "zh-CN", "pricing"])
        .assert()
        .code(2)
        .stdout(predicate::str::contains("用法："))
        .stdout(predicate::str::contains("命令:"))
        .stdout(predicate::str::contains("选项:"))
        .stdout(predicate::str::contains("显示帮助"))
        .stdout(predicate::str::contains("Usage:").not())
        .stdout(predicate::str::contains("Commands:").not())
        .stdout(predicate::str::contains("Options:").not());
}
#[test]
fn test_invalid_command() {
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.arg("invalid-command").assert().failure();
}

#[test]
fn test_invalid_subcommand() {
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.arg("models").arg("invalid-flag").assert().failure();
}

#[test]
fn test_pricing_command_missing_model() {
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.arg("pricing").assert().failure();
}

#[test]
fn test_models_with_invalid_date_format() {
    let tmp = create_empty_fixture_dir();
    cmd_with_home(tmp.path())
        .arg("models")
        .args(["--client", "opencode"])
        .arg("--no-spinner")
        .arg("--since")
        .arg("invalid-date")
        .assert()
        .code(2);
}

#[test]
fn test_models_with_invalid_year() {
    let tmp = create_empty_fixture_dir();
    cmd_with_home(tmp.path())
        .arg("models")
        .args(["--client", "opencode"])
        .arg("--no-spinner")
        .arg("--year")
        .arg("not-a-year")
        .assert()
        .code(2);
}

#[test]
fn test_local_scope_rejects_nonexistent_home() {
    cargo_bin_cmd!("tokenx")
        .args([
            "--language",
            "en",
            "models",
            "--home",
            "/definitely/not/a/tokenx/home",
            "--no-spinner",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "--home must be an existing directory",
        ));
}

#[test]
fn test_date_presets_are_mutually_exclusive() {
    cargo_bin_cmd!("tokenx")
        .args([
            "--language",
            "en",
            "models",
            "--week",
            "--month",
            "--no-spinner",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("cannot be used with"));
}

#[test]
fn test_custom_date_range_must_be_ordered() {
    let home = TempDir::new().unwrap();
    cmd_with_home(home.path())
        .args([
            "models",
            "--since",
            "2026-07-15",
            "--until",
            "2026-07-14",
            "--no-spinner",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("must not be later"));
}

#[test]
fn json_report_suppresses_spinner_without_explicit_no_spinner() {
    let tmp = create_empty_fixture_dir();
    let output = cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice::<serde_json::Value>(&output.stdout).expect("valid JSON report");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("Scanning session data..."), "{stderr}");
    assert!(!stderr.contains("\x1b[?25l"), "{stderr}");
}

#[test]
fn test_theme_flag_is_owned_by_tui() {
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.args(["--language", "en", "tui", "--theme", "blue", "--help"])
        .assert()
        .success();

    let mut root = cargo_bin_cmd!("tokenx");
    root.args(["--theme", "blue"]).assert().code(2);
}

#[test]
fn test_tui_accepts_every_canonical_theme_before_terminal_validation() {
    const THEME_NAMES: [&str; 18] = [
        "green",
        "halloween",
        "teal",
        "blue",
        "pink",
        "purple",
        "orange",
        "monochrome",
        "ylgnbu",
        "graphite",
        "lagoon",
        "dusk",
        "inkstone-xuanmo",
        "inkstone-xuanmo-dimmed",
        "inkstone-xuanzhi",
        "inkstone-xuanzhi-dimmed",
        "inkstone-canghai",
        "inkstone-qingci",
    ];

    for theme in THEME_NAMES {
        cargo_bin_cmd!("tokenx")
            .args(["tui", "--theme", theme, "--language", "en", "--no-spinner"])
            .assert()
            .code(2)
            .stderr(predicate::str::contains(
                "TUI requires an interactive terminal",
            ))
            .stderr(predicate::str::contains("invalid theme").not());
    }
}

#[test]
fn test_tui_rejects_unknown_theme_and_lists_valid_values() {
    let output = cargo_bin_cmd!("tokenx")
        .args(["--language", "en", "tui", "--theme", "ultraviolet"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("invalid theme `ultraviolet`"),
        "stderr: {stderr}"
    );
    for theme in [
        "green",
        "halloween",
        "teal",
        "blue",
        "pink",
        "purple",
        "orange",
        "monochrome",
        "ylgnbu",
        "graphite",
        "lagoon",
        "dusk",
        "inkstone-xuanmo",
        "inkstone-xuanmo-dimmed",
        "inkstone-xuanzhi",
        "inkstone-xuanzhi-dimmed",
        "inkstone-canghai",
        "inkstone-qingci",
    ] {
        assert!(
            stderr.contains(theme),
            "valid theme `{theme}` missing from stderr: {stderr}"
        );
    }
}

#[test]
fn test_debug_flag_is_owned_by_tui() {
    let mut cmd = cargo_bin_cmd!("tokenx");
    cmd.args(["tui", "--debug", "--help"]).assert().success();

    let mut root = cargo_bin_cmd!("tokenx");
    root.arg("--debug").assert().code(2);
}

#[test]
fn test_tui_refresh_modes_are_mutually_exclusive() {
    cargo_bin_cmd!("tokenx")
        .args(["--language", "en", "tui", "--refresh", "30", "--no-refresh"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("cannot be used with"));
}

#[test]
fn test_opencode_invalid_sqlite_payload_is_rejected_without_losing_good_rows() {
    let tmp = TempDir::new().unwrap();
    prime_pricing_cache(tmp.path());
    let conn = create_opencode_sqlite_at(&tmp.path().join(".local/share/opencode/opencode.db"));
    conn.execute(
        "INSERT INTO message (id, session_id, data) VALUES (?1, ?2, ?3)",
        rusqlite::params![
            "invalid-payload-row",
            "session-1",
            r#"{"role":"assistant","modelID":["not","a","string"],"providerID":"openai","tokens":{"input":10,"output":5,"reasoning":0,"cache":{"read":0,"write":0}},"time":{"created":1733011200000}}"#
        ],
    )
    .unwrap();
    insert_opencode_message(
        &conn,
        "good-row",
        "session-1",
        "",
        r#"{"role":"assistant","modelID":"gpt-5.5","providerID":"openai","tokens":{"input":10,"output":5,"reasoning":0,"cache":{"read":0,"write":0}},"time":{"created":1733011200000}}"#,
    );
    drop(conn);

    cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner", "--language", "en"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"degradedInputs\": 1"))
        .stdout(predicate::str::contains("\"rejectedRecords\": 1"))
        .stdout(predicate::str::contains("\"failedInputs\": 0"))
        .stdout(predicate::str::contains("gpt-5.5"))
        .stderr(predicate::str::contains(
            "Data health: 1 degraded input(s), 1 rejected record(s), 0 partial input(s), 0 failed input(s)",
        ));
}

#[test]
fn claude_current_format_uses_native_prices_and_recorded_tokens_on_generation_hits() {
    let tmp = TempDir::new().unwrap();
    let project = tmp.path().join(".claude/projects/-project");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("session.jsonl"),
        include_str!("../../tokenx-engine/tests/fixtures/claude_2_1_302.jsonl"),
    )
    .unwrap();
    let litellm: serde_json::Value = serde_json::from_str(include_str!(
        "../../tokenx-engine/tests/fixtures/litellm_claude_pricing.json"
    ))
    .unwrap();
    let openrouter = serde_json::json!({"anthropic/claude-opus-5.5": {
        "input_cost_per_token": 0.000004, "output_cost_per_token": 0.000020
    }});
    let cache = tmp.path().join(".tokenx/cache");
    for (name, data) in [
        ("litellm", litellm),
        ("openrouter", openrouter),
        ("models-dev", serde_json::json!({})),
    ] {
        tokenx_engine::pricing::cache::save_cache(&cache, &format!("pricing-{name}.json"), &data)
            .unwrap();
    }
    let run = || {
        let output = cmd_with_home(tmp.path())
            .args(["models", "--client", "claude", "--json", "--no-spinner"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice::<serde_json::Value>(&output).unwrap()
    };
    let cold = run();
    let warm = run();
    assert_eq!(cold["data"]["totals"]["tokens"], 211);
    assert!((cold["data"]["totals"]["cost"].as_f64().unwrap() - 0.000698).abs() < 1e-12);
    assert_eq!(cold["metadata"]["pricingStatus"], "available");
    assert_eq!(
        cold["metadata"]["pricingDiagnostics"],
        serde_json::json!([])
    );
    assert_eq!(cold["health"]["rejectedRecords"], 0);
    assert_eq!(warm["data"], cold["data"]);
    assert_eq!(warm["metadata"]["pricingStatus"], "available");
}

// ── Date filtering tests ───────────────────────────────────────────────────

#[test]
fn test_models_with_since_until_filter() {
    let tmp = create_temp_fixture_dir();
    cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .args(["--since", "2024-06-01", "--until", "2024-06-30"])
        .assert()
        .success()
        .stdout(predicate::str::contains("claude-sonnet-4"))
        .stdout(predicate::str::contains("gpt-4o").not());
}

#[test]
fn test_models_with_year_filter() {
    let tmp = create_temp_fixture_dir();
    cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .args(["--year", "2024"])
        .assert()
        .success()
        .stdout(predicate::str::contains("claude-sonnet-4"))
        .stdout(predicate::str::contains("gpt-4o").not());
}

#[test]
fn test_models_home_override_uses_the_explicit_home() {
    let real_home = create_temp_fixture_dir();
    let conflicting_home = create_conflicting_opencode_fixture_dir();

    let output = cmd_with_process_home(conflicting_home.path())
        .args([
            "models",
            "--json",
            "--client",
            "opencode",
            "--no-spinner",
            "--home",
            real_home.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(model_token_sum(&json, "input"), 2400);
    assert_eq!(model_token_sum(&json, "output"), 1000);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("gemini-2.5-pro"));
}

#[test]
fn test_codex_models_home_override_uses_the_explicit_home() {
    let real_home = create_codex_fixture_dir();
    let conflicting_home = create_conflicting_codex_fixture_dir();

    let output = cmd_with_process_home(conflicting_home.path())
        .args([
            "models",
            "--json",
            "--client",
            "codex",
            "--no-spinner",
            "--home",
            real_home.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(model_token_sum(&json, "input"), 100);
    assert_eq!(model_token_sum(&json, "output"), 30);
    assert_eq!(model_token_sum(&json, "cacheRead"), 20);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("\"gpt-5\""));
}

fn codex_models_json(home: &Path, args: &[&str]) -> serde_json::Value {
    let output = offline_cmd_with_home(home)
        .args(["models", "--json", "--client", "codex", "--no-spinner"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn test_codex_compressed_history_models_match_plain_and_cached_reports() {
    let tmp = create_codex_fixture_dir();
    let plain = tmp.path().join(".codex/sessions/session-1.jsonl");
    let archive = plain.with_extension("jsonl.zst");
    let content = fs::read(&plain).unwrap();
    fs::write(&archive, zstd::encode_all(content.as_slice(), 0).unwrap()).unwrap();
    let archive_size = fs::metadata(&archive).unwrap().len();
    let mut expected = None;

    // First scan both copies, then only the cached archive after migration.
    for pass in 0..3 {
        if pass == 1 {
            fs::remove_file(&plain).unwrap();
        }
        let json = codex_models_json(tmp.path(), &[]);
        assert_eq!(json["health"]["complete"], true);
        assert_eq!(model_token_sum(&json, "input"), 100);
        assert_eq!(model_token_sum(&json, "cacheRead"), 20);
        assert_eq!(model_token_sum(&json, "output"), 30);
        assert_eq!(json["data"]["totals"]["tokens"], 150);
        if let Some(expected) = &expected {
            assert_eq!(&json["data"], expected);
            assert_eq!(json["metadata"]["inputFootprint"]["codex"], archive_size);
        } else {
            expected = Some(json["data"].clone());
        }
    }
}

#[test]
fn test_codex_cache_write_tokens_and_cost_survive_cached_models_projection() {
    let tmp = TempDir::new().unwrap();
    prime_pricing_cache(tmp.path());
    let sessions = tmp.path().join(".codex/sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join("cache-write.jsonl"),
        concat!(
            r#"{"type":"session_meta","payload":{"id":"cache-write","model_provider":"openai"}}"#,
            "\n",
            r#"{"type":"turn_context","payload":{"model":"gpt-5.6-sol"}}"#,
            "\n",
            r#"{"timestamp":"2026-09-06T03:19:35Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":2600,"cached_input_tokens":2000,"cache_write_input_tokens":400,"output_tokens":100,"total_tokens":2700},"last_token_usage":{"input_tokens":2600,"cached_input_tokens":2000,"cache_write_input_tokens":400,"output_tokens":100,"total_tokens":2700}}}}"#,
            "\n",
        ),
    )
    .unwrap();
    fs::write(
        tmp.path().join(".tokenx/custom-pricing.json"),
        r#"{"models":{"gpt-5.6-sol":{
            "input_cost_per_million_tokens":4,
            "output_cost_per_million_tokens":20,
            "cache_read_input_token_cost_per_million_tokens":0.4,
            "cache_creation_input_token_cost_per_million_tokens":5
        }}}"#,
    )
    .unwrap();

    // Exercise both cold acquisition and a subsequent cached invocation.
    for _ in 0..2 {
        let json = codex_models_json(tmp.path(), &[]);
        assert_eq!(model_rows(&json).len(), 1);
        assert_eq!(model_token_sum(&json, "input"), 200);
        assert_eq!(model_token_sum(&json, "output"), 100);
        assert_eq!(model_token_sum(&json, "cacheRead"), 2000);
        assert_eq!(model_token_sum(&json, "cacheWrite"), 400);
        assert_eq!(json["data"]["totals"]["tokens"], 2700);
        // (200 * 4 + 100 * 20 + 2000 * 0.4 + 400 * 5) / 1_000_000.
        let expected_cost = 0.0056;
        assert!((json["data"]["totals"]["cost"].as_f64().unwrap() - expected_cost).abs() < 1e-12);
        assert!((model_rows(&json)[0]["cost"].as_f64().unwrap() - expected_cost).abs() < 1e-12);
    }
}

#[test]
fn test_language_flag_selects_chinese_output() {
    let tmp = TempDir::new().unwrap();

    cargo_bin_cmd!("tokenx")
        .args([
            "tui",
            "--home",
            tmp.path().to_str().unwrap(),
            "--language",
            "zh-CN",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("TUI 需要交互式终端"));
}

#[test]
fn test_settings_language_selects_chinese_without_a_flag() {
    let tmp = TempDir::new().unwrap();
    let config_dir = TempDir::new().unwrap();
    fs::write(
        config_dir.path().join("settings.json"),
        r#"{"language":"zh-CN"}"#,
    )
    .unwrap();

    cargo_bin_cmd!("tokenx")
        .env("TOKENX_CONFIG_DIR", config_dir.path())
        .args(["tui", "--home", tmp.path().to_str().unwrap()])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("TUI 需要交互式终端"));
}

#[test]
fn test_tui_accepts_home_but_requires_an_interactive_terminal() {
    let tmp = TempDir::new().unwrap();

    cargo_bin_cmd!("tokenx")
        .args([
            "tui",
            "--home",
            tmp.path().to_str().unwrap(),
            "--language",
            "en",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "TUI requires an interactive terminal",
        ));
}

#[test]
fn test_models_with_since_only() {
    let tmp = create_temp_fixture_dir();
    cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .args(["--since", "2025-01-01"])
        .assert()
        .success()
        .stdout(predicate::str::contains("gpt-4o"))
        .stdout(predicate::str::contains("anthropic").not());
}

#[test]
fn test_models_with_until_only() {
    let tmp = create_temp_fixture_dir();
    cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .args(["--until", "2024-12-31"])
        .assert()
        .success()
        .stdout(predicate::str::contains("claude-sonnet-4"))
        .stdout(predicate::str::contains("gpt-4o").not());
}

#[test]
fn test_models_with_no_matching_date() {
    let tmp = create_temp_fixture_dir();
    let output = cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .args(["--since", "2099-01-01", "--until", "2099-12-31"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        model_rows(&json).is_empty(),
        "No models expected for future date range"
    );
}

// ── Client filtering tests ─────────────────────────────────────────────────

#[test]
fn test_models_with_client_filter_opencode() {
    let tmp = create_temp_fixture_dir();
    let output = cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    for model in model_rows(&json) {
        assert_eq!(model["clients"], serde_json::json!(["opencode"]));
    }
}

#[test]
fn test_models_dsh_usage_is_stable_across_cold_and_warm_cache() {
    let tmp = create_dsh_fixture_dir();

    for pass in ["cold", "warm"] {
        let output = cmd_with_home(tmp.path())
            .args(["models", "--json", "--client", "dsh", "--no-spinner"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{pass} pass failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let rows = model_rows(&document);
        assert_eq!(rows.len(), 1, "{pass} pass");
        let row = &rows[0];
        assert_eq!(row["modelId"], "deepseek-reasoner", "{pass} pass");
        assert_eq!(row["provider"], "deepseek", "{pass} pass");
        assert_eq!(row["clients"], serde_json::json!(["dsh"]), "{pass} pass");
        assert_eq!(row["tokens"]["input"], 2995, "{pass} pass");
        assert_eq!(row["tokens"]["output"], 19, "{pass} pass");
        assert_eq!(row["tokens"]["reasoning"], 62, "{pass} pass");
        assert_eq!(row["tokens"]["cacheRead"], 2823, "{pass} pass");
        assert_eq!(row["tokens"]["total"], 5899, "{pass} pass");
        assert_eq!(row["sessionCount"], 2, "{pass} pass");
        assert_eq!(document["health"]["complete"], true, "{pass} pass");
    }

    cmd_with_home(tmp.path())
        .args(["models", "--client", "dsh", "--no-spinner"])
        .assert()
        .success()
        .stdout(predicate::str::contains("DeepSeek Harness"));
}

#[test]
fn test_models_dsh_v3_today_usage_replaces_migration_source_with_cold_warm_parity() {
    let tmp = create_empty_fixture_dir();
    let directory = tmp.path().join(".dsh/sessions/workspace/current-session");
    fs::create_dir_all(&directory).unwrap();
    let today = jiff::Timestamp::now().as_millisecond();
    let earlier = today - 2 * 24 * 60 * 60 * 1000;
    let usage = |id: &str, time: i64, turn: i64, input: i64| {
        serde_json::json!({
            "type": "assistant/message", "time": time, "seq": turn,
            "data": {
                "turn": turn, "step": 0,
                "message": {"id": id, "source": {"provider": "deepseek", "model": "deepseek-reasoner"}},
                "usage": {"inputTokens": input, "outputTokens": 60, "reasoningTokens": 50, "cacheReadTokens": 30}
            }
        }).to_string()
    };
    fs::write(
        directory.join("session.jsonl"),
        format!("{}\n", usage("old-migration-identity", today, 1, 9000)),
    )
    .unwrap();
    let lines = [
        r#"{"type":"session","version":3,"id":"current-session","isSeeded":false}"#.to_owned(),
        usage("earlier", earlier, 1, 1000),
        usage("today", today, 2, 10),
    ]
    .join("\n")
        + "\n";
    let current = directory.join("session.v3.jsonl");
    fs::write(&current, lines).unwrap();

    for pass in ["cold", "warm"] {
        let output = cmd_with_home(tmp.path())
            .args([
                "models",
                "--json",
                "--client",
                "dsh",
                "--today",
                "--no-spinner",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{pass}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let rows = model_rows(&document);
        assert_eq!(rows.len(), 1, "{pass}");
        assert_eq!(rows[0]["tokens"]["input"], 10, "{pass}");
        assert_eq!(rows[0]["tokens"]["output"], 10, "{pass}");
        assert_eq!(rows[0]["tokens"]["reasoning"], 50, "{pass}");
        assert_eq!(rows[0]["tokens"]["cacheRead"], 30, "{pass}");
        assert_eq!(rows[0]["tokens"]["total"], 100, "{pass}");
        assert_eq!(rows[0]["sessionCount"], 1, "{pass}");
        assert_eq!(document["health"]["cleanInputs"], 1, "{pass}");
        assert_eq!(document["health"]["complete"], true, "{pass}");
    }

    // A damaged current generation must stay visible as a failure, without
    // reviving the migration source or the previously cached current usage.
    fs::write(current, [0x28, 0xb5, 0x2f, 0xfd, 0x00]).unwrap();
    let output = cmd_with_home(tmp.path())
        .args([
            "models",
            "--json",
            "--client",
            "dsh",
            "--today",
            "--no-spinner",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(model_rows(&document).is_empty());
    assert_eq!(document["health"]["failedInputs"], 1);
    assert_eq!(document["health"]["complete"], false);
}

#[test]
fn test_models_dsh_corrupt_zstd_is_reported_as_unavailable() {
    let tmp = create_empty_fixture_dir();
    let path = tmp
        .path()
        .join(".dsh/sessions/workspace/session/session.jsonl.zstd");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, [0x28, 0xb5, 0x2f, 0xfd, 0x00]).unwrap();

    let output = cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "dsh", "--no-spinner"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(model_rows(&document).is_empty());
    assert_eq!(document["health"]["complete"], false);
    assert_eq!(document["health"]["failedInputs"], 1);
    assert!(document["health"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| issue["client"] == "dsh" && issue["issue"] == "input-unavailable"));
}

#[test]
fn gemini_home_selects_the_named_project_tree_across_warm_reads() {
    let home = create_empty_fixture_dir();
    let profile = TempDir::new().unwrap();
    let write_project = |root: &Path, input: i64| {
        let project = root.join("tmp/demo");
        fs::create_dir_all(project.join("chats")).unwrap();
        fs::write(project.join(".project_root"), "/work/demo").unwrap();
        let session = serde_json::json!({
            "sessionId":"s1", "messages":[{"id":"m1","type":"gemini","model":"gemini-2.5-pro",
                "timestamp":"2026-12-21T07:00:00Z","tokens":{"input":input}}]
        });
        fs::write(project.join("chats/session-01.json"), session.to_string()).unwrap();
    };
    write_project(&home.path().join(".gemini"), 11);
    write_project(profile.path(), 99);
    let report = |root: &Path, explicit_home: bool| {
        let mut cmd = cmd_with_home(home.path());
        cmd.env("GEMINI_CLI_HOME", root).args([
            "models",
            "--offline",
            "--client",
            "gemini",
            "--json",
            "--no-spinner",
        ]);
        if explicit_home {
            cmd.arg("--home").arg(home.path());
        }
        let document: serde_json::Value =
            serde_json::from_slice(&cmd.assert().success().get_output().stdout).unwrap();
        assert_eq!(document["health"]["complete"], true);
        document["data"]["totals"]["tokens"].as_u64().unwrap()
    };
    assert_eq!(report(profile.path(), false), 0);
    write_project(&profile.path().join(".gemini"), 22);
    cmd_with_home(home.path())
        .env("GEMINI_CLI_HOME", profile.path())
        .args(["--offline", "cache", "warm", "--client", "gemini"])
        .assert()
        .success();
    assert_eq!(report(profile.path(), false), 22);
    assert_eq!(report(profile.path(), true), 11);
    assert_eq!(report(Path::new("   "), false), 11);
    assert_eq!(report(home.path(), false), 11);
}

#[test]
fn test_models_dsh_honors_dsh_home_but_explicit_home_disables_it() {
    let sandbox = create_empty_fixture_dir();
    let custom = TempDir::new().unwrap();
    let custom_path = custom
        .path()
        .join("sessions/workspace/custom-session/session.jsonl");
    fs::create_dir_all(custom_path.parent().unwrap()).unwrap();
    fs::write(
        &custom_path,
        concat!(
            r#"{"type":"session","id":"custom-session","cwd":"/work"}"#,
            "\n",
            r#"{"type":"assistant/message","seq":1,"time":1786669454772,"data":{"message":{"source":{"provider":"p","model":"custom-model"}},"usage":{"inputTokens":10,"outputTokens":20}}}"#,
            "\n"
        ),
    )
    .unwrap();
    let default_path = sandbox
        .path()
        .join(".dsh/sessions/workspace/default-session/session.jsonl");
    fs::create_dir_all(default_path.parent().unwrap()).unwrap();
    fs::write(
        &default_path,
        concat!(
            r#"{"type":"session","id":"default-session","cwd":"/work"}"#,
            "\n",
            r#"{"type":"assistant/message","seq":1,"time":1786669454772,"data":{"message":{"source":{"provider":"p","model":"default-model"}},"usage":{"inputTokens":30,"outputTokens":40}}}"#,
            "\n"
        ),
    )
    .unwrap();

    let output = cmd_with_home(sandbox.path())
        .env("DSH_HOME", custom.path())
        .args(["models", "--json", "--client", "dsh", "--no-spinner"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(model_rows(&document).len(), 1);
    assert_eq!(model_rows(&document)[0]["modelId"], "custom-model");

    let output = cmd_with_home(sandbox.path())
        .env("DSH_HOME", "   ")
        .args(["models", "--json", "--client", "dsh", "--no-spinner"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(model_rows(&document).len(), 1);
    assert_eq!(model_rows(&document)[0]["modelId"], "default-model");

    let output = cmd_with_home(sandbox.path())
        .env("DSH_HOME", custom.path())
        .args([
            "models",
            "--home",
            sandbox.path().to_str().unwrap(),
            "--json",
            "--client",
            "dsh",
            "--no-spinner",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(model_rows(&document).len(), 1);
    assert_eq!(model_rows(&document)[0]["modelId"], "default-model");
}

#[test]
fn opencode_v2_xdg_wal_and_cross_channel_usage_survive_warm_reads() {
    let home = create_empty_fixture_dir();
    let xdg = TempDir::new().unwrap();
    let path = xdg.path().join("opencode/opencode-next.db");
    let conn = create_opencode_sqlite_at(&path);
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA wal_autocheckpoint=0;
         CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, parent_id TEXT);
         CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, data TEXT);
         INSERT INTO session_v2 VALUES ('root', '/work/project', NULL);",
    )
    .unwrap();
    let data = |id| {
        serde_json::json!({
            "id": id, "model": {"id": "opencode-test-model", "providerID": "test"},
            "time": {"created": 1783882279705_i64},
            "tokens": {"input": 10, "output": 5, "reasoning": 2, "cache": {"read": 3, "write": 1}}
        })
    };
    for (row, id) in [("a", "msg-a"), ("b", "msg-b"), ("fork-a", "msg-a")] {
        conn.execute(
            "INSERT INTO session_message VALUES (?1, 'root', 'assistant', ?2)",
            rusqlite::params![row, data(id).to_string()],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO session_message VALUES ('bad', 'root', 'assistant', '{')",
        [],
    )
    .unwrap();
    let copied = create_opencode_sqlite_at(&xdg.path().join("opencode/opencode-stable.db"));
    let mut v1 = data("msg-a");
    v1["role"] = serde_json::json!("assistant");
    v1["modelID"] = serde_json::json!("opencode-test-model");
    v1["providerID"] = serde_json::json!("test");
    insert_opencode_message(&copied, "copied", "root", "/work/project", &v1.to_string());
    let report = |data_root: &std::ffi::OsStr, explicit_home: bool| {
        let mut command = offline_cmd_with_home(home.path());
        command.env("XDG_DATA_HOME", data_root).args([
            "models",
            "--client",
            "opencode",
            "--json",
            "--no-spinner",
        ]);
        if explicit_home {
            command.arg("--home").arg(home.path());
        }
        serde_json::from_slice::<serde_json::Value>(&command.assert().success().get_output().stdout)
            .unwrap()
    };
    // Keep the v2 connection open: the newly committed usage is still in WAL.
    for _ in 0..2 {
        let document = report(xdg.path().as_os_str(), false);
        assert_eq!(model_rows(&document).len(), 1);
        assert_eq!(model_token_sum(&document, "input"), 20);
        assert_eq!(model_token_sum(&document, "output"), 10);
        assert_eq!(model_token_sum(&document, "reasoning"), 4);
        assert_eq!(document["health"]["rejectedRecords"], 1);
    }
    for (root, explicit_home) in [
        (std::ffi::OsStr::new(""), false),
        (xdg.path().as_os_str(), true),
    ] {
        let document = report(root, explicit_home);
        assert!(model_rows(&document).is_empty());
        assert_eq!(document["health"]["complete"], true);
    }
}

#[test]
fn test_models_with_client_filter_multiple() {
    let tmp = create_temp_fixture_dir();
    cmd_with_home(tmp.path())
        .args([
            "models",
            "--json",
            "--client",
            "opencode",
            "--client",
            "claude",
            "--no-spinner",
        ])
        .assert()
        .success();
}

#[test]
fn test_models_with_repeated_client_filter() {
    let tmp = create_temp_fixture_dir();
    cmd_with_home(tmp.path())
        .args([
            "models",
            "--json",
            "--no-spinner",
            "--client",
            "opencode",
            "--client",
            "claude",
            "--client",
            "codex",
            "--client",
            "gemini",
            "--client",
            "amp",
            "--client",
            "droid",
            "--client",
            "openclaw",
            "--client",
            "pi",
        ])
        .assert()
        .success();
}

#[test]
fn test_models_client_and_date_combined() {
    let tmp = create_temp_fixture_dir();
    cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .args(["--year", "2025"])
        .assert()
        .success()
        .stdout(predicate::str::contains("gpt-4o"))
        .stdout(predicate::str::contains("anthropic").not());
}

// ── JSON output validation tests ───────────────────────────────────────────

#[test]
fn codex_service_tier_prices_and_warnings_survive_generation_cache() {
    for tier_available in [true, false] {
        let tmp = create_codex_fixture_dir();
        let session = tmp.path().join(".codex/sessions/session-1.jsonl");
        let original = fs::read_to_string(&session).unwrap();
        fs::write(
            &session,
            format!(
                "{}\n{original}",
                serde_json::json!({
                    "type":"event_msg", "payload":{"type":"thread_settings_applied",
                        "thread_settings":{"service_tier":"priority"}}
                })
            ),
        )
        .unwrap();
        let mut rates = serde_json::json!({
            "litellm_provider":"openai",
            "input_cost_per_token":1.0, "output_cost_per_token":2.0,
            "cache_read_input_token_cost":0.25
        });
        if tier_available {
            rates["input_cost_per_token_priority"] = 4.0.into();
            rates["output_cost_per_token_priority"] = 7.0.into();
            rates["cache_read_input_token_cost_priority"] = 0.5.into();
        }
        tokenx_engine::pricing::cache::save_cache(
            &tmp.path().join(".tokenx/cache"),
            "pricing-litellm.json",
            &serde_json::json!({
                "gpt-4o-mini":rates,
                "gmi/openai/gpt-4o-mini":{"input_cost_per_token":1.0,"output_cost_per_token":2.0}
            }),
        )
        .unwrap();
        // Cold scan, warm input shards, then a verified generation.
        for pass in 0..3 {
            if pass == 2 {
                warm_codex_generation(tmp.path());
            }
            let document = codex_models_json(tmp.path(), &["--offline"]);
            let rows = model_rows(&document);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["tokens"]["input"], 100);
            assert_eq!(rows[0]["cost"], if tier_available { 620.0 } else { 0.0 });
            assert_eq!(
                document["metadata"]["pricingStatus"],
                if tier_available {
                    "available"
                } else {
                    "availableWithWarnings"
                }
            );
            let diagnostics = document["metadata"]["pricingDiagnostics"]
                .as_array()
                .unwrap();
            assert_eq!(diagnostics.len(), usize::from(!tier_available));
            if !tier_available {
                assert_eq!(diagnostics[0]["kind"], "serviceTierUnavailable");
                assert!(diagnostics[0]["message"]
                    .as_str()
                    .unwrap()
                    .contains("priority"));
            }
        }
    }
}

#[test]
fn codex_compound_provider_keeps_its_reseller_tariff() {
    let tmp = create_codex_fixture_dir();
    let session = tmp.path().join(".codex/sessions/session-1.jsonl");
    let usage = fs::read_to_string(&session).unwrap();
    let metadata = serde_json::json!({
        "type": "session_meta", "payload": {"model_provider": "gmi/openai"}
    });
    fs::write(session, format!("{metadata}\n{usage}")).unwrap();
    tokenx_engine::pricing::cache::save_cache(
        &tmp.path().join(".tokenx/cache"),
        "pricing-litellm.json",
        &serde_json::json!({
            "gpt-4o-mini":{"litellm_provider":"openai","input_cost_per_token":1.0},
            "gmi/openai/gpt-4o-mini":{
                "input_cost_per_token":3.0,"output_cost_per_token":4.0,"cache_read_input_token_cost":0.5
            }
        }),
    ).unwrap();

    let result = offline_cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "codex", "--no-spinner"])
        .assert()
        .success();
    let document: serde_json::Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    let row = &model_rows(&document)[0];
    assert_eq!(
        row["costProvenance"]["sources"][0]["matchedKey"],
        "gmi/openai/gpt-4o-mini"
    );
    assert_eq!(row["cost"], 430.0);
}

#[test]
fn test_every_local_json_command_uses_the_common_envelope() {
    let tmp = create_empty_fixture_dir();
    let invocations: &[&[&str]] = &[&["models", "--json", "--client", "opencode", "--no-spinner"]];

    for invocation in invocations {
        let output = cmd_with_home(tmp.path())
            .args(*invocation)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{} failed: {}",
            invocation.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        let document: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
                panic!("{} returned invalid JSON: {error}", invocation.join(" "))
            });
        let mut keys = document
            .as_object()
            .expect("report envelope must be an object")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["data", "health", "metadata"],
            "{} returned a non-standard envelope",
            invocation.join(" ")
        );
        assert!(document["metadata"]["processingTimeMs"].is_number());
        assert!(document["metadata"]["inputFootprint"].is_object());
    }
}

#[test]
fn claude_one_hour_cache_prices_and_warnings_survive_input_cache_and_repricing() {
    for hourly in [None, Some(0.0), Some(2e-5)] {
        let tmp = create_empty_fixture_dir();
        let project = tmp.path().join(".claude/projects/-fixture");
        fs::create_dir_all(&project).unwrap();
        let records = [0, 100_000].into_iter().enumerate().map(|(index, hourly)| {
            serde_json::json!({
                "type": "assistant", "timestamp": "2026-09-21T10:00:00Z", "cwd": "/fixture",
                "requestId": format!("request-{index}"),
                "message": {"id": format!("message-{index}"), "model": "claude-sonnet-4.6", "usage": {
                    "cache_creation_input_tokens": 100_000,
                    "cache_creation": {"ephemeral_5m_input_tokens": 100_000 - hourly, "ephemeral_1h_input_tokens": hourly}
                }}
            }).to_string()
        }).collect::<Vec<_>>().join("\n");
        fs::write(project.join("session.jsonl"), records).unwrap();
        let mut rates = serde_json::json!({
            "input_cost_per_token": 1e-5, "cache_creation_input_token_cost": 1.25e-5
        });
        if let Some(hourly) = hourly {
            rates["cache_creation_input_token_cost_above_1hr"] = hourly.into();
        }
        let cache_dir = tmp.path().join(".tokenx/cache");
        tokenx_engine::pricing::cache::save_cache(
            &cache_dir,
            "pricing-litellm.json",
            &serde_json::json!({"claude-sonnet-4.6": rates}),
        )
        .unwrap();
        let read = || {
            let output = offline_cmd_with_home(tmp.path())
                .args(["models", "--json", "--client", "claude", "--no-spinner"])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
        };
        for _ in 0..2 {
            let document = read();
            let rows = model_rows(&document);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["tokens"]["cacheWrite"], 200_000);
            assert_eq!(rows[0]["tokens"]["total"], 200_000);
            assert!(
                (rows[0]["cost"].as_f64().unwrap() - (1.25 + hourly.unwrap_or(0.0) * 100_000.0))
                    .abs()
                    < 1e-12
            );
            let diagnostics = document["metadata"]["pricingDiagnostics"]
                .as_array()
                .unwrap();
            assert_eq!(diagnostics.len(), usize::from(hourly.is_none()));
            assert_eq!(
                document["metadata"]["pricingStatus"],
                if hourly.is_some() {
                    "available"
                } else {
                    "availableWithWarnings"
                }
            );
            if hourly.is_none() {
                assert_eq!(diagnostics[0]["kind"], "cacheWrite1hUnavailable");
                assert!(diagnostics[0]["message"]
                    .as_str()
                    .unwrap()
                    .contains("1 usage records"));
            }
        }
        let shards = fs::read_dir(cache_dir.join("shards"))
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let modified = fs::metadata(&path).unwrap().modified().unwrap();
                (path, modified)
            })
            .collect::<Vec<_>>();
        assert!(!shards.is_empty());
        let new_hourly = hourly.unwrap_or(0.0) + 5e-6;
        rates["cache_creation_input_token_cost_above_1hr"] = new_hourly.into();
        tokenx_engine::pricing::cache::save_cache(
            &cache_dir,
            "pricing-litellm.json",
            &serde_json::json!({"claude-sonnet-4.6": rates}),
        )
        .unwrap();
        let repriced = read();
        assert!(
            (model_rows(&repriced)[0]["cost"].as_f64().unwrap() - (1.25 + new_hourly * 100_000.0))
                .abs()
                < 1e-12
        );
        assert!(repriced["metadata"]["pricingDiagnostics"]
            .as_array()
            .unwrap()
            .is_empty());
        for (path, modified) in shards {
            assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), modified);
        }
    }
}

#[test]
fn one_hour_cache_rates_are_visible_in_pricing_lookup_and_overrides() {
    let tmp = create_empty_fixture_dir();
    let rates = serde_json::json!({
        "input_cost_per_token": 1e-5,
        "cache_creation_input_token_cost_above_1hr": 2e-5,
        "cache_creation_input_token_cost_above_1hr_above_200k_tokens": 4e-5
    });
    tokenx_engine::pricing::cache::save_cache(
        &tmp.path().join(".tokenx/cache"),
        "pricing-litellm.json",
        &serde_json::json!({"claude-sonnet-4.6": rates}),
    )
    .unwrap();
    let output = offline_cmd_with_home(tmp.path())
        .args([
            "pricing",
            "lookup",
            "claude-sonnet-4.6",
            "--json",
            "--no-spinner",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        document["pricing"]["cacheCreationInputTokenCostAbove1hr"],
        2e-5
    );
    assert_eq!(
        document["pricing"]["cacheCreationInputTokenCostAbove1hrAbove200kTokens"],
        4e-5
    );
    offline_cmd_with_home(tmp.path())
        .args(["pricing", "lookup", "claude-sonnet-4.6", "--no-spinner"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Cache Write (1h): $20.00"));
    fs::write(
        tmp.path().join(".tokenx/custom-pricing.json"),
        serde_json::json!({"models": {"claude-sonnet-4.6": rates}}).to_string(),
    )
    .unwrap();
    let output = offline_cmd_with_home(tmp.path())
        .args(["pricing", "overrides", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        document["models"][0]["cacheCreationInputTokenCostPerMillionTokensAbove1hr"],
        20.0
    );
    assert_eq!(
        document["models"][0]["cacheCreationInputTokenCostPerMillionTokensAbove1hrAbove200kTokens"],
        40.0
    );
}

#[test]
fn test_models_json_offline_without_pricing_cache_still_succeeds() {
    let tmp = create_temp_fixture_dir_without_pricing_cache();
    let output = offline_cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(model_token_sum(&json, "input"), 2400);
    assert_eq!(model_token_sum(&json, "output"), 1000);
    assert_eq!(model_rows(&json).len(), 2);
    let total_cost = json["data"]["totals"]["cost"].as_f64().unwrap();
    assert_eq!(total_cost, 0.0);
    assert_eq!(json["metadata"]["pricingStatus"], "unavailable");
    assert!(!json["metadata"]["pricingDiagnostics"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn test_models_json_offline_custom_only_reports_incomplete_public_pricing() {
    let tmp = create_temp_fixture_dir_without_pricing_cache();
    let product_root = tmp.path().join(".tokenx");
    fs::create_dir_all(&product_root).unwrap();
    fs::write(
        product_root.join("custom-pricing.json"),
        r#"{"models":{"gpt-4o":{"input_cost_per_million_tokens":1.0,"output_cost_per_million_tokens":2.0}}}"#,
    )
    .unwrap();

    let output = offline_cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["metadata"]["pricingStatus"], "availableWithWarnings");
    assert!(json["data"]["totals"]["cost"].as_f64().unwrap() > 0.0);
    assert!(json["metadata"]["pricingDiagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|diagnostic| diagnostic["message"]
            .as_str()
            .is_some_and(|message| message.contains("pricing cache missing"))));
}

#[test]
fn test_models_table_uses_tui_metric_columns() {
    let tmp = create_temp_fixture_dir();
    cmd_with_home(tmp.path())
        .args([
            "models",
            "--client",
            "opencode",
            "--no-spinner",
            "--language",
            "en",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Cache×"))
        .stdout(predicate::str::contains("Cost/1M"));
}

#[test]
fn test_models_json_offline_uses_stale_pricing_cache_when_available() {
    let tmp = create_temp_fixture_dir_without_pricing_cache();
    write_pricing_cache(tmp.path(), 1);

    let output = offline_cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let total_cost = json["data"]["totals"]["cost"].as_f64().unwrap();
    assert!(
        (total_cost - 0.0209).abs() < 1e-9,
        "unexpected totalCost: {total_cost}"
    );
    assert_eq!(json["health"]["complete"], true);
    assert_eq!(json["metadata"]["pricingStatus"], "cachedFallback");
}

// ── Group-by strategy tests ────────────────────────────────────────────────

fn assert_models_json_schema(json: &serde_json::Value) {
    assert_eq!(json["data"]["groupBy"], "model");
    assert!(json["data"].get("models").is_some(), "Missing models field");
    assert!(
        json["data"]["totals"].get("tokens").is_some(),
        "Missing totals.tokens"
    );
    assert!(
        json["data"]["totals"].get("cost").is_some(),
        "Missing totals.cost"
    );
    assert!(
        json["metadata"].get("processingTimeMs").is_some(),
        "Missing processingTimeMs"
    );
    assert!(
        json["metadata"]["inputFootprint"]["opencode"]
            .as_u64()
            .is_some_and(|bytes| bytes > 0),
        "Missing confirmed OpenCode input footprint"
    );
    assert!(json["health"].get("inputDataBytes").is_none());

    let models = model_rows(json);
    assert!(!models.is_empty(), "Should have models from fixture data");
    let first = &models[0];
    assert!(first.get("clients").is_some());
    assert!(first.get("modelId").is_some());
    assert!(first.get("displayName").is_some());
    assert!(first.get("model").is_none());
    assert!(first.get("provider").is_some());
    let tokens = first["tokens"].as_object().expect("tokens object");
    for field in [
        "input",
        "output",
        "reasoning",
        "displayedOutput",
        "cacheRead",
        "cacheWrite",
        "total",
    ] {
        assert!(tokens.contains_key(field), "Missing tokens.{field}");
    }
    assert!(first.get("cost").is_some());
    assert!(first.get("sessionCount").is_some());
}

fn assert_models_json_totals(json: &serde_json::Value) {
    let sum_tokens: u64 = model_rows(json)
        .iter()
        .map(|model| model["tokens"]["total"].as_u64().unwrap())
        .sum();
    let total_tokens = json["data"]["totals"]["tokens"].as_u64().unwrap();

    assert_eq!(json["health"]["complete"], true);

    assert_eq!(sum_tokens, total_tokens);
}

fn assert_model_group_rows(json: &serde_json::Value) {
    assert_eq!(json["data"]["groupBy"].as_str().unwrap(), "model");

    let models: Vec<&str> = model_rows(json)
        .iter()
        .map(|e| e["modelId"].as_str().unwrap())
        .collect();
    let unique_models: std::collections::HashSet<&&str> = models.iter().collect();
    assert_eq!(
        models.len(),
        unique_models.len(),
        "group-by model should produce unique model entries"
    );
    for entry in model_rows(json) {
        assert!(entry.get("clients").is_some());
        assert!(
            entry.get("workspaceKey").is_none(),
            "group-by model entries should not expose workspaceKey"
        );
        assert!(
            entry.get("workspaceLabel").is_none(),
            "group-by model entries should not expose workspaceLabel"
        );
        assert!(entry.get("sessionId").is_none());
    }
}

#[test]
fn models_default_and_explicit_grouping_share_json_contract() {
    let tmp = create_temp_fixture_dir();
    let default_output = cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .output()
        .unwrap();
    let explicit_output = cmd_with_home(tmp.path())
        .args([
            "models",
            "--json",
            "--client",
            "opencode",
            "--no-spinner",
            "--group-by",
            "model",
        ])
        .output()
        .unwrap();
    assert!(default_output.status.success());
    assert!(explicit_output.status.success());
    let default_json: serde_json::Value = serde_json::from_slice(&default_output.stdout).unwrap();
    let explicit_json: serde_json::Value = serde_json::from_slice(&explicit_output.stdout).unwrap();
    for document in [&default_json, &explicit_json] {
        assert_models_json_schema(document);
        assert_models_json_totals(document);
        assert_model_group_rows(document);
    }
    assert_eq!(default_json["data"], explicit_json["data"]);
}

#[test]
fn test_models_reports_project_reasoning_into_output() {
    let tmp = TempDir::new().expect("failed to create temp dir");
    let base = tmp.path();
    prime_pricing_cache(base);
    let sessions = base.join(".omp/agent/sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join("reasoning.jsonl"),
        concat!(
            r#"{"type":"session","id":"reasoning-session","timestamp":"2026-01-01T00:00:00.000Z","cwd":"/tmp"}"#,
            "\n",
            r#"{"type":"message","id":"reasoning-message","parentId":null,"timestamp":"2026-01-01T00:00:01.000Z","message":{"role":"assistant","model":"gpt-5.5","provider":"openai","usage":{"input":100,"output":50,"cacheRead":10,"cacheWrite":5,"reasoningTokens":25,"totalTokens":165}}}"#,
            "\n"
        ),
    )
    .unwrap();

    let json_output = cmd_with_home(base)
        .args([
            "models",
            "--json",
            "--client",
            "omp",
            "--no-spinner",
            "--language",
            "en",
        ])
        .output()
        .unwrap();
    assert!(
        json_output.status.success(),
        "command failed: {json_output:?}"
    );
    let json: serde_json::Value = serde_json::from_slice(&json_output.stdout).unwrap();
    let tokens = &json["data"]["models"][0]["tokens"];
    assert_eq!(tokens["output"], 25);
    assert_eq!(tokens["reasoning"], 25);
    assert_eq!(tokens["displayedOutput"], 50);
    assert_eq!(tokens["total"], 165);
    assert_eq!(json["data"]["totals"]["tokens"], 165);

    let table_output = cmd_with_home(base)
        .args([
            "models",
            "--client",
            "omp",
            "--no-spinner",
            "--language",
            "en",
        ])
        .output()
        .unwrap();
    assert!(
        table_output.status.success(),
        "command failed: {table_output:?}"
    );
    let stdout = String::from_utf8(table_output.stdout).unwrap();
    assert!(!stdout.contains("Reasoning"), "unexpected output: {stdout}");
    let model_row = stdout
        .lines()
        .find(|line| line.contains("gpt-5.5"))
        .expect("model row");
    assert!(model_row.contains(" 50 "), "unexpected row: {model_row}");
    assert!(
        stdout.contains("Total: 165 token"),
        "unexpected output: {stdout}"
    );
}

#[test]
fn test_models_report_clamps_reasoning_above_output() {
    let tmp = TempDir::new().expect("failed to create temp dir");
    let base = tmp.path();
    prime_pricing_cache(base);
    let sessions = base.join(".omp/agent/sessions");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join("invalid-reasoning-breakdown.jsonl"),
        concat!(
            r#"{"type":"session","id":"reasoning-overflow-session","timestamp":"2026-01-01T00:00:00.000Z","cwd":"/tmp"}"#,
            "\n",
            r#"{"type":"message","id":"reasoning-overflow-message","parentId":null,"timestamp":"2026-01-01T00:00:01.000Z","message":{"role":"assistant","model":"gpt-5.5","provider":"openai","usage":{"input":100,"output":50,"cacheRead":10,"cacheWrite":5,"reasoningTokens":51,"totalTokens":165}}}"#,
            "\n"
        ),
    )
    .unwrap();

    let output = cmd_with_home(base)
        .args(["models", "--json", "--client", "omp", "--no-spinner"])
        .output()
        .unwrap();
    assert!(output.status.success(), "command failed: {output:?}");

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let tokens = &json["data"]["models"][0]["tokens"];
    assert_eq!(tokens["output"], 0);
    assert_eq!(tokens["reasoning"], 50);
    assert_eq!(tokens["displayedOutput"], 50);
    assert_eq!(tokens["total"], 165);
    assert_eq!(json["data"]["totals"]["tokens"], 165);
    assert!(json.get("warnings").is_none());
}

#[test]
fn test_models_group_by_client_provider_model() {
    let tmp = create_temp_fixture_dir();
    let output = cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .args(["--group-by", "client,provider,model"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        json["data"]["groupBy"].as_str().unwrap(),
        "client,provider,model"
    );

    for entry in model_rows(&json) {
        assert!(entry.get("clients").is_some(), "Entry must have clients");
        assert!(entry.get("provider").is_some(), "Entry must have provider");
        assert!(entry.get("modelId").is_some(), "Entry must have modelId");
        assert!(
            entry.get("displayName").is_some(),
            "Entry must have displayName"
        );
    }
}

#[test]
fn test_models_group_by_client_model() {
    let tmp = create_temp_fixture_dir();
    let output = cmd_with_home(tmp.path())
        .args([
            "models",
            "--json",
            "--client",
            "opencode",
            "--no-spinner",
            "--group-by",
            "client,model",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["data"]["groupBy"], "client,model");
    assert!(model_rows(&json)
        .iter()
        .all(|model| model["clients"] == serde_json::json!(["opencode"])));
}

#[test]
fn test_models_rejects_noncanonical_groupings() {
    let tmp = create_empty_fixture_dir();
    for group_by in [
        "session",
        "session,model",
        "client,session,model",
        "client-model",
        "client-provider-model",
        "workspace-model",
    ] {
        cmd_with_home(tmp.path())
            .args(["models", "--no-spinner", "--group-by", group_by])
            .assert()
            .code(2)
            .stderr(predicate::str::contains("Invalid group-by value"));
    }
}

#[test]
fn test_models_group_by_workspace_model_uses_unknown_bucket_for_unsupported_clients() {
    let tmp = create_temp_fixture_dir();
    let output = cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .args(["--group-by", "workspace,model"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["data"]["groupBy"].as_str().unwrap(), "workspace,model");

    assert!(!model_rows(&json).is_empty());
    for entry in model_rows(&json) {
        assert!(
            entry.get("workspaceKey").is_some(),
            "workspace grouping entries should always expose workspaceKey"
        );
        assert!(entry["workspaceKey"].is_null());
        assert!(
            entry.get("workspaceLabel").is_some(),
            "workspace grouping entries should always expose workspaceLabel"
        );
        assert_eq!(
            entry["workspaceLabel"].as_str().unwrap(),
            "Unknown workspace"
        );
    }
}

#[test]
fn test_models_group_by_workspace_model_surfaces_workspace_fields_for_qwen() {
    let tmp = create_qwen_workspace_fixture_dir();
    let output = cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "qwen", "--no-spinner"])
        .args(["--group-by", "workspace,model"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["data"]["groupBy"].as_str().unwrap(), "workspace,model");

    let entries = model_rows(&json);
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0]["workspaceKey"].as_str().unwrap(),
        "demo-workspace"
    );
    assert_eq!(
        entries[0]["workspaceLabel"].as_str().unwrap(),
        "demo-workspace"
    );
    assert_eq!(entries[0]["modelId"].as_str().unwrap(), "qwen3.5-plus");
    assert_eq!(entries[0]["displayName"].as_str().unwrap(), "qwen3.5-plus");
}

#[test]
fn test_models_group_by_workspace_model_surfaces_workspace_fields_for_codex() {
    let tmp = create_codex_workspace_fixture_dir();
    let output = cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "codex", "--no-spinner"])
        .args(["--group-by", "workspace,model"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["data"]["groupBy"].as_str().unwrap(), "workspace,model");

    let entries = model_rows(&json);
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0]["workspaceKey"].as_str().unwrap(),
        "/Users/alice/codex-workspace"
    );
    assert_eq!(
        entries[0]["workspaceLabel"].as_str().unwrap(),
        "codex-workspace"
    );
    assert_eq!(entries[0]["modelId"].as_str().unwrap(), "gpt-5.4");
    assert_eq!(entries[0]["displayName"].as_str().unwrap(), "gpt-5.4");
}

#[test]
fn test_models_group_by_workspace_model_merges_claude_project_path_with_codex_pi_cwd() {
    let tmp = create_mixed_workspace_fixture_dir();
    let output = cmd_with_home(tmp.path())
        .args([
            "models",
            "--json",
            "--client",
            "claude,codex,pi",
            "--no-spinner",
        ])
        .args(["--group-by", "workspace,model"])
        .output()
        .unwrap();
    assert!(output.status.success(), "command failed: {:?}", output);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["data"]["groupBy"].as_str().unwrap(), "workspace,model");

    let entries = model_rows(&json);
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0]["workspaceKey"].as_str().unwrap(),
        "/Users/alice/shared-workspace"
    );
    assert_eq!(
        entries[0]["workspaceLabel"].as_str().unwrap(),
        "shared-workspace"
    );
    assert_eq!(entries[0]["modelId"].as_str().unwrap(), "gpt-5.4");
    assert_eq!(entries[0]["displayName"].as_str().unwrap(), "gpt-5.4");
    assert_eq!(entries[0]["tokens"]["input"].as_u64().unwrap(), 60);
    assert_eq!(entries[0]["tokens"]["output"].as_u64().unwrap(), 30);
    assert_eq!(entries[0]["sessionCount"].as_u64().unwrap(), 3);

    let mut clients = entries[0]["clients"]
        .as_array()
        .unwrap()
        .iter()
        .map(|client| client.as_str().unwrap())
        .collect::<Vec<_>>();
    clients.sort_unstable();
    assert_eq!(clients, vec!["claude", "codex", "pi"]);
}

#[test]
fn test_omp_fork_usage_and_cost_are_counted_once_with_cached_inputs() {
    let tmp = TempDir::new().unwrap();
    prime_pricing_cache(tmp.path());
    fs::write(
        tmp.path().join(".tokenx/custom-pricing.json"),
        r#"{"models":{"gpt-5.5":{
            "input_cost_per_million_tokens":4,
            "output_cost_per_million_tokens":20,
            "cache_read_input_token_cost_per_million_tokens":0.4,
            "cache_creation_input_token_cost_per_million_tokens":5
        }}}"#,
    )
    .unwrap();
    let sessions = tmp.path().join(".omp/agent/sessions/project");
    fs::create_dir_all(&sessions).unwrap();
    let response = serde_json::json!({
        "type": "message", "id": "entry-response", "timestamp": "2026-01-01T00:00:01Z",
        "message": {
            "role": "assistant", "model": "gpt-5.5", "provider": "openai",
            "responseId": "shared-response",
            "usage": {
                "input": 100, "output": 50, "cacheRead": 10, "cacheWrite": 5,
                "reasoningTokens": 25,
                "orchestration": {"input": 7, "output": 2, "cacheRead": 3},
                "totalTokens": 177
            }
        }
    });
    let mut entry_only = response.clone();
    entry_only["id"] = "entry-without-response-id".into();
    entry_only["message"]
        .as_object_mut()
        .unwrap()
        .remove("responseId");
    let mut new_response = response.clone();
    new_response["message"]["responseId"] = "new-response".into();
    for (session, entries) in [
        ("original", vec![&response, &entry_only]),
        ("fork", vec![&response, &entry_only, &new_response]),
    ] {
        let header = serde_json::json!({"type": "session", "id": session, "cwd": "/tmp/project"});
        let mut content = format!("{header}\n");
        for entry in entries {
            content.push_str(&format!("{entry}\n"));
        }
        fs::write(sessions.join(format!("{session}.jsonl")), content).unwrap();
    }

    for pass in ["cold", "warm", "remaining-copy"] {
        if pass == "remaining-copy" {
            fs::remove_file(sessions.join("original.jsonl")).unwrap();
        }
        let output = cmd_with_home(tmp.path())
            .args(["models", "--json", "--client", "omp", "--no-spinner"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{pass}: {output:?}");
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json["health"]["complete"], true, "{pass}");
        assert_eq!(json["health"]["rejectedRecords"], 0, "{pass}");
        assert_eq!(json["data"]["totals"]["tokens"], 531, "{pass}");
        let rows = model_rows(&json);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["tokens"]["input"], 321);
        assert_eq!(rows[0]["tokens"]["output"], 81);
        assert_eq!(rows[0]["tokens"]["reasoning"], 75);
        assert_eq!(rows[0]["tokens"]["cacheRead"], 39);
        assert_eq!(rows[0]["tokens"]["cacheWrite"], 15);
        // Three real calls: (107 * 4 + 52 * 20 + 13 * 0.4 + 5 * 5) / 1M each.
        assert!((json["data"]["totals"]["cost"].as_f64().unwrap() - 0.0044946).abs() < 1e-12);
    }
}

#[test]
fn test_models_client_filter_splits_pi_and_omp_sessions() {
    let tmp = create_mixed_workspace_fixture_dir();

    let pi_output = cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "pi", "--no-spinner"])
        .output()
        .unwrap();
    assert!(
        pi_output.status.success(),
        "command failed: {:?}",
        pi_output
    );
    let pi_json: serde_json::Value = serde_json::from_slice(&pi_output.stdout).unwrap();
    let pi_entries = model_rows(&pi_json);
    assert_eq!(pi_entries.len(), 1);
    assert_eq!(pi_entries[0]["clients"], serde_json::json!(["pi"]));
    assert_eq!(pi_entries[0]["tokens"]["input"].as_u64().unwrap(), 30);
    assert_eq!(pi_entries[0]["tokens"]["output"].as_u64().unwrap(), 15);

    let omp_output = cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "omp", "--no-spinner"])
        .output()
        .unwrap();
    assert!(
        omp_output.status.success(),
        "command failed: {:?}",
        omp_output
    );
    let omp_json: serde_json::Value = serde_json::from_slice(&omp_output.stdout).unwrap();
    let omp_entries = model_rows(&omp_json);
    assert_eq!(omp_entries.len(), 1);
    assert_eq!(omp_entries[0]["clients"], serde_json::json!(["omp"]));
    assert_eq!(omp_entries[0]["tokens"]["input"].as_u64().unwrap(), 40);
    assert_eq!(omp_entries[0]["tokens"]["output"].as_u64().unwrap(), 20);
}

#[test]
fn test_models_group_by_workspace_model_surfaces_workspace_fields_for_opencode() {
    let tmp = create_opencode_workspace_fixture_dir();
    let output = cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .args(["--group-by", "workspace,model"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["data"]["groupBy"].as_str().unwrap(), "workspace,model");

    let entries = model_rows(&json);
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0]["workspaceKey"].as_str().unwrap(),
        "/Users/alice/opencode-workspace"
    );
    assert_eq!(
        entries[0]["workspaceLabel"].as_str().unwrap(),
        "opencode-workspace"
    );
    assert_eq!(entries[0]["modelId"].as_str().unwrap(), "claude-sonnet-4");
    assert_eq!(
        entries[0]["displayName"].as_str().unwrap(),
        "claude-sonnet-4"
    );
}

// ── Pricing command tests ──────────────────────────────────────────────────

#[test]
fn test_pricing_command_success() {
    let tmp = create_pricing_fixture_dir();
    let mut cmd = cmd_with_home(tmp.path());
    cmd.args([
        "pricing",
        "lookup",
        "claude-sonnet-4-20250514",
        "--no-spinner",
        "--language",
        "en",
    ])
    .assert()
    .success()
    .stdout(predicate::str::contains("Pricing for"))
    .stdout(predicate::str::contains("Input"))
    .stdout(predicate::str::contains("Output"));
}

#[test]
fn test_pricing_command_json() {
    let tmp = create_pricing_fixture_dir();
    let output = cmd_with_home(tmp.path())
        .args([
            "pricing",
            "lookup",
            "claude-sonnet-4-20250514",
            "--json",
            "--no-spinner",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(json.get("modelId").is_some(), "Missing modelId");
    assert!(json.get("matchedKey").is_some(), "Missing matchedKey");
    assert!(json.get("pricingSource").is_some(), "Missing pricingSource");
    assert!(json.get("pricing").is_some(), "Missing pricing");

    let pricing = &json["pricing"];
    assert!(pricing.get("inputCostPerToken").is_some());
    assert!(pricing.get("outputCostPerToken").is_some());
}

#[test]
fn test_pricing_command_with_pricing_source() {
    let tmp = create_pricing_fixture_dir();
    let mut cmd = cmd_with_home(tmp.path());
    cmd.args([
        "pricing",
        "lookup",
        "claude-sonnet-4-20250514",
        "--pricing-source",
        "litellm",
        "--no-spinner",
    ])
    .assert()
    .success();
}

#[test]
fn test_pricing_command_invalid_pricing_source() {
    let tmp = create_pricing_fixture_dir();
    let mut cmd = cmd_with_home(tmp.path());
    cmd.args([
        "pricing",
        "lookup",
        "claude-sonnet-4-20250514",
        "--pricing-source",
        "invalid-pricing-source",
        "--no-spinner",
    ])
    .assert()
    .failure();
}

#[test]
fn test_pricing_command_canonicalizes_input_before_exact_lookup() {
    let tmp = TempDir::new().expect("failed to create temp dir");
    write_fireworks_pricing_cache(tmp.path());

    let output = cmd_with_home(tmp.path())
        .args([
            "pricing",
            "lookup",
            "accounts/fireworks/models/deepseek-v4-pro",
            "--no-spinner",
        ])
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("deepseek/deepseek-v4-pro"),
        "expected the canonical exact catalog row, got: {stdout}"
    );
    assert!(
        !stdout.contains("deepseek-r1-0528-distill-qwen3-8b"),
        "an exact lookup must not report an unrelated catalog row: {stdout}"
    );
}

#[test]
fn test_pricing_command_json_preserves_time_period_prices() {
    let tmp = TempDir::new().expect("failed to create temp dir");
    write_fireworks_pricing_cache(tmp.path());

    let output = cmd_with_home(tmp.path())
        .args([
            "pricing",
            "lookup",
            "deepseek-v4-pro",
            "--json",
            "--no-spinner",
        ])
        .output()
        .unwrap();

    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let periods = json["pricing"]["timePeriodPrices"].as_array().unwrap();

    assert_eq!(periods.len(), 1);
    assert_eq!(periods[0]["utcStart"], 0);
    assert_eq!(periods[0]["utcEnd"], 100);
    assert_eq!(periods[0]["inputCostPerToken"], 0.0000005);
}

#[test]
fn test_models_command_reports_malformed_settings() {
    let tmp = create_empty_fixture_dir();
    write_settings_json(tmp.path(), r#"{"scanner":{"extraScanPaths":[]}"#);

    cmd_with_home(tmp.path())
        .args([
            "models",
            "--home",
            tmp.path().to_str().unwrap(),
            "--no-spinner",
            "--language",
            "en",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("failed to parse settings JSON"))
        .stderr(predicate::str::contains(
            settings_json_path(tmp.path()).display().to_string(),
        ));
}

#[test]
fn invalid_settings_range_is_invalid_execution_environment() {
    let tmp = create_empty_fixture_dir();
    write_settings_json(tmp.path(), r#"{"autoRefreshMs":1}"#);

    cmd_with_home(tmp.path())
        .args([
            "models",
            "--home",
            tmp.path().to_str().unwrap(),
            "--no-spinner",
            "--language",
            "en",
        ])
        .assert()
        .code(2)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("invalid autoRefreshMs 1"));
}

#[test]
fn non_utf8_settings_is_invalid_execution_environment() {
    let tmp = create_empty_fixture_dir();
    let path = settings_json_path(tmp.path());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"{\"colorPalette\":\"\xff\"}").unwrap();

    cmd_with_home(tmp.path())
        .args([
            "models",
            "--home",
            tmp.path().to_str().unwrap(),
            "--no-spinner",
            "--language",
            "en",
        ])
        .assert()
        .code(2)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("failed to parse settings JSON"));
}

#[test]
fn unreadable_settings_path_remains_an_operational_error() {
    let tmp = create_empty_fixture_dir();
    let path = settings_json_path(tmp.path());
    fs::create_dir_all(&path).unwrap();

    cmd_with_home(tmp.path())
        .args([
            "models",
            "--home",
            tmp.path().to_str().unwrap(),
            "--no-spinner",
            "--language",
            "en",
        ])
        .assert()
        .code(1)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("failed to read settings file"));
}

#[test]
fn test_models_json_routes_claude_desktop_diagnostic_to_stderr() {
    let tmp = create_empty_fixture_dir();
    fs::create_dir_all(tmp.path().join("Library/Application Support/Claude")).unwrap();

    let output = cmd_with_home(tmp.path())
        .args([
            "models",
            "--client",
            "claude",
            "--json",
            "--no-spinner",
            "--language",
            "en",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(json.get("diagnostics").is_none());
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("Tokenx counts Claude Code JSONL transcripts"));
}

// ── Table report tests ─────────────────────────────────────────────────────

#[test]
fn test_models_table_output() {
    let tmp = create_temp_fixture_dir();
    cmd_with_home(tmp.path())
        .args([
            "models",
            "--client",
            "opencode",
            "--no-spinner",
            "--language",
            "en",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Token Usage by Model"));
}

#[test]
fn test_models_table_with_client_filter() {
    let tmp = create_temp_fixture_dir();
    cmd_with_home(tmp.path())
        .args(["models", "--client", "opencode", "--no-spinner"])
        .args(["--year", "2024"])
        .assert()
        .success()
        .stdout(predicate::str::contains("2024"));
}

// ── Benchmark flag tests ───────────────────────────────────────────────────

#[test]
fn test_models_benchmark_flag() {
    let tmp = create_temp_fixture_dir();
    cmd_with_home(tmp.path())
        .args([
            "models",
            "--client",
            "opencode",
            "--no-spinner",
            "--language",
            "en",
            "--benchmark",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Processing time").not())
        .stderr(predicate::str::contains("Processing time"));
}

// ── Empty fixture tests ────────────────────────────────────────────────────

#[test]
fn test_models_empty_fixture() {
    let tmp = create_empty_fixture_dir();
    let output = cmd_with_home(tmp.path())
        .args(["models", "--json", "--client", "opencode", "--no-spinner"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let entries = model_rows(&json);
    assert!(
        entries.is_empty(),
        "Empty fixture should produce no entries"
    );
    assert_eq!(json["data"]["totals"]["tokens"].as_u64().unwrap(), 0);
    assert_eq!(json["data"]["totals"]["cost"].as_f64().unwrap(), 0.0);
}

// ── Root command ownership tests ───────────────────────────────────────────

#[test]
fn cache_warm_writes_to_canonical_path() {
    let tmp = create_temp_fixture_dir();
    let config_dir = tmp.path().join("custom-config-root");
    prime_override_pricing_cache(&config_dir);

    cmd_with_home(tmp.path())
        .env("TOKENX_CONFIG_DIR", &config_dir)
        .args(["cache", "warm", "--client", "opencode"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Generation cache warmed"));

    assert!(
        config_dir.join("cache/generation.bin").exists(),
        "cache warm should populate the canonical cache path"
    );
}

fn warm_codex_generation(home: &Path) {
    cmd_with_home(home)
        .args(["--offline", "cache", "warm", "--client", "codex"])
        .assert()
        .success();
}

#[test]
fn models_reuses_a_verified_generation_without_accessing_shards() {
    let tmp = create_codex_fixture_dir();
    let home = tmp.path();
    let cache = home.join(".tokenx/cache");
    let catalog = cache.join("pricing-openrouter.json");
    fs::remove_file(&catalog).unwrap();
    warm_codex_generation(home);
    let generation = cache.join("generation.bin");
    let original = fs::read(&generation).unwrap();
    fs::rename(cache.join("shards"), cache.join("saved-shards")).unwrap();

    // The catalog is still unavailable, but its diagnostic has changed.
    fs::write(&catalog, "invalid").unwrap();
    let report = codex_models_json(home, &["--offline", "--group-by", "client,model"]);
    assert_eq!(report["data"]["totals"]["tokens"], 150);
    assert_eq!(report["data"]["groupBy"], "client,model");
    assert_eq!(report["health"]["complete"], true);
    assert!(report["metadata"]["pricingDiagnostics"][0]["message"]
        .as_str()
        .unwrap()
        .contains("pricing cache ignored"));
    assert!(!cache.join("shards").exists());
    assert_eq!(fs::read(generation).unwrap(), original);
}

#[test]
fn models_rechecks_inputs_and_acquisition_settings_even_for_a_fresh_generation() {
    let tmp = create_codex_fixture_dir();
    let home = tmp.path();
    warm_codex_generation(home);
    let cache = home.join(".tokenx/cache");
    let generation = cache.join("generation.bin");
    let original = fs::read(&generation).unwrap();

    let filtered = codex_models_json(home, &["--offline", "--since", "2027-01-01"]);
    assert_eq!(filtered["data"]["totals"]["tokens"], 0);
    tokenx_engine::pricing::cache::save_cache(
        &cache,
        "pricing-litellm.json",
        &serde_json::json!({"gpt-4o-mini": {"input_cost_per_token": 1.0}}),
    )
    .unwrap();
    assert_eq!(
        codex_models_json(home, &["--offline"])["data"]["totals"]["cost"],
        100.0
    );

    prime_pricing_cache(home);
    fs::remove_file(home.join(".codex/sessions/session-1.jsonl")).unwrap();
    let empty = codex_models_json(home, &["--offline"]);
    assert_eq!(empty["data"]["totals"]["tokens"], 0);
    assert_eq!(empty["metadata"]["inputFootprint"]["codex"], 0);
    assert_eq!(fs::read(generation).unwrap(), original);
}

#[cfg(unix)]
#[test]
fn models_exposes_new_discovery_failures_and_retries_degraded_generations() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    prime_pricing_cache(home);
    warm_codex_generation(home);

    // Neither scan yields any input units, so their fingerprints match.
    let root = home.join(".codex");
    fs::write(&root, "not a directory").unwrap();
    assert_eq!(
        codex_models_json(home, &["--offline"])["health"]["failedInputs"],
        1
    );
    warm_codex_generation(home);
    fs::remove_file(root).unwrap();
    assert_eq!(
        codex_models_json(home, &["--offline"])["health"]["complete"],
        true
    );
}

#[test]
fn models_reports_generation_corruption_and_rebuilds_without_overwriting_it() {
    let tmp = create_codex_fixture_dir();
    let home = tmp.path();
    let generation = home.join(".tokenx/cache/generation.bin");
    fs::write(&generation, "invalid").unwrap();
    let output = cmd_with_home(home)
        .arg("--offline")
        .args(["models", "--client", "codex", "--json", "--no-spinner"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Generation cache warning"))
        .stderr(predicate::str::contains("decode failure"));
    let report: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(report["data"]["totals"]["tokens"], 150);
    assert_eq!(fs::read(generation).unwrap(), b"invalid");
}

#[test]
fn billing_scoped_lookup_and_override_listing_are_offline_and_explicit() {
    let home = TempDir::new().unwrap();
    let config = home.path().join(".tokenx");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("custom-pricing.json"),serde_json::json!({
        "models":{"gpt-5":{"input_cost_per_token":10}},
        "provider_overrides":[{"provider_id":"Gateway-A","model_id":"gpt-5","pricing":{"input_cost_per_token":0,"output_cost_per_token":0}}]
    }).to_string()).unwrap();
    let output = offline_cmd_with_home(home.path())
        .args([
            "pricing",
            "lookup",
            "openai/gpt-5",
            "--pricing-source",
            "custom",
            "--billing-provider",
            " GATEWAY-A ",
            "--json",
            "--no-spinner",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["billingProvider"], "gateway-a");
    assert_eq!(doc["pricing"]["inputCostPerToken"], 0.0);
    assert!(!config.join("cache/pricing-litellm.json").exists());
    let output = offline_cmd_with_home(home.path())
        .args(["pricing", "overrides", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["count"], 2);
    assert!(doc["models"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["billingProvider"] == "gateway-a"));
}
