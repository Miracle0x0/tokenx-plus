use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Barrier;

const FILES: usize = 256;
const WORKERS: usize = 4;

fn write_sessions(home: &Path) {
    let codex = home.join(".codex/sessions");
    // Self-contained transcripts can publish checkpoints without external
    // project metadata, so both clients exercise the shared cache.
    let claude = home.join(".claude/transcripts");
    fs::create_dir_all(&codex).unwrap();
    fs::create_dir_all(&claude).unwrap();
    let usage = json!({"input_tokens":100,"output_tokens":10,"total_tokens":110});
    for i in 0..FILES {
        let timestamp = format!("2026-01-01T00:00:01.{i:03}Z");
        let id = format!("019b0000-0000-7000-8000-{i:012x}");
        let events = [
            json!({"timestamp":timestamp,"type":"session_meta","payload":{"id":id,"model_provider":"openai"}}),
            json!({"type":"turn_context","payload":{"model":"gpt-4o-mini"}}),
            json!({"timestamp":timestamp,"type":"event_msg","payload":{"type":"token_count",
                "info":{"total_token_usage":usage,"last_token_usage":usage}}}),
        ];
        fs::write(
            codex.join(format!("rollout-{id}.jsonl")),
            events.map(|row| format!("{row}\n")).concat(),
        )
        .unwrap();
        let assistant = json!({"type":"assistant","timestamp":timestamp,"sessionId":id,
            "requestId":format!("req-{i}"),"message":{"id":format!("msg-{i}"),
                "model":"claude-sonnet-4","usage":{"input_tokens":30,"output_tokens":5}}});
        fs::write(claude.join(format!("{id}.jsonl")), format!("{assistant}\n")).unwrap();
    }
}

fn check_report(home: &Path, start: &Barrier) {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("tokenx"));
    command
        .current_dir(home)
        .env("HOME", home)
        .env("TOKENX_CONFIG_DIR", home.join("config"))
        .env("RAYON_NUM_THREADS", "4")
        .args(["--language", "en", "models", "--home"])
        .arg(home)
        .args([
            "--offline",
            "--json",
            "--no-spinner",
            "--client",
            "codex,claude",
            "--group-by",
            "client,model",
        ]);
    start.wait();
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["health"]["cleanInputs"], FILES * 2, "{report}");
    assert_eq!(report["health"]["issues"], json!([]));
    let rows = report["data"]["models"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for (client, input, output) in [("claude", 30, 5), ("codex", 100, 10)] {
        let row = rows
            .iter()
            .find(|row| row["clients"] == json!([client]))
            .unwrap();
        assert_eq!(row["tokens"]["input"], FILES * input);
        assert_eq!(row["tokens"]["output"], FILES * output);
        assert_eq!(row["sessionCount"], FILES);
    }
}

#[test]
fn overlapping_offline_reports_share_cold_and_warm_shards() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    write_sessions(home);
    let start = Barrier::new(WORKERS);
    for _ in 0..3 {
        std::thread::scope(|scope| {
            for _ in 0..WORKERS {
                scope.spawn(|| check_report(home, &start));
            }
        });
        let shards = fs::read_dir(home.join("config/cache/shards"))
            .unwrap()
            .flat_map(|bucket| fs::read_dir(bucket.unwrap().path()).unwrap())
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "bin"))
            .count();
        assert_eq!(shards, 2 * FILES);
    }
}
