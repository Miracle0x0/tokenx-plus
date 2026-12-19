//! Grok Build agent-host snapshots share the legacy completion bucket contract.
use super::completion::{self, ModelUsage, Usage};
use crate::input_health::{InputFailure, RecordRejectionReason as Rejection, ScannedInput};
use crate::records::{
    error::{SessionParseError, SessionParseResult},
    utils::parse_timestamp_value,
    workspace_metadata_from_key, UsageRecord,
};
use crate::TokenBreakdown;
use serde::Deserialize;
use serde_json::{value::RawValue, Value};
use std::{collections::HashMap, path::Path};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot<'a> {
    #[serde(alias = "session_id")]
    session_id: Option<String>,
    #[serde(alias = "updated_at")]
    updated_at: Option<Value>,
    #[serde(borrow)]
    session: Option<&'a RawValue>,
    #[serde(borrow, default)]
    turns: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reading {
    #[serde(alias = "modelId", alias = "model_id", alias = "primary_model_id")]
    primary_model_id: Option<String>,
    #[serde(alias = "turn_id")]
    turn_id: Option<String>,
    #[serde(alias = "turn_number")]
    turn_number: Option<u64>,
    #[serde(alias = "ended_at", alias = "completedAt", alias = "completed_at")]
    ended_at: Option<Value>,
    #[serde(alias = "started_at")]
    started_at: Option<Value>,
    #[serde(alias = "updated_at")]
    updated_at: Option<Value>,
    #[serde(flatten)]
    usage: Usage,
}

impl Reading {
    fn model(&self) -> Option<&str> {
        self.primary_model_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let models = self.usage.model_usage.as_ref()?;
                if models.len() == 1 {
                    models.keys().next().map(String::as_str)
                } else {
                    None
                }
            })
    }
}

fn companion(path: &Path, name: &str, scanned: &mut ScannedInput) -> Option<String> {
    match std::fs::read_to_string(path.with_file_name(name)) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            scanned.interrupted = Some(InputFailure::new(
                "read Grok session metadata",
                error.to_string(),
            ));
            None
        }
    }
}

fn timestamp(value: Option<&Value>) -> Option<i64> {
    value.and_then(parse_timestamp_value).filter(|t| *t > 0)
}

fn metadata(path: &Path, scanned: &mut ScannedInput) -> Value {
    let Some(text) = companion(path, "meta.json", scanned) else {
        return Value::Null;
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(value) if value.is_object() => value,
        _ => {
            scanned.rejections.record(Rejection::MalformedRecord);
            Value::Null
        }
    }
}

fn session_id<'a>(
    explicit: Option<&'a str>,
    meta: &'a Value,
    path: &'a Path,
) -> SessionParseResult<&'a str> {
    explicit
        .or_else(|| meta["sessionId"].as_str())
        .or_else(|| path.parent()?.file_name()?.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SessionParseError::invalid("validate Grok snapshot", "missing session id"))
}

fn is_companion(path: &Path) -> SessionParseResult<bool> {
    path.with_file_name("updates.jsonl")
        .try_exists()
        .map_err(|e| SessionParseError::at_path(path, "inspect legacy Grok sibling", e))
}

pub(super) fn parse(path: &Path) -> SessionParseResult<ScannedInput> {
    if is_companion(path)? {
        return Ok(ScannedInput::default());
    }
    let bytes = std::fs::read(path)
        .map_err(|e| SessionParseError::at_path(path, "read Grok usage snapshot", e))?;
    let snapshot: Snapshot = serde_json::from_slice(&bytes)
        .map_err(|e| SessionParseError::at_path(path, "decode Grok usage snapshot", e))?;
    let mut scanned = ScannedInput::default();
    let meta = metadata(path, &mut scanned);
    let session = session_id(snapshot.session_id.as_deref(), &meta, path)?;
    let workspace = meta["workspacePaths"]
        .as_array()
        .into_iter()
        .flatten()
        .chain([&meta["workspacePath"], &meta["workspace"]])
        .filter_map(Value::as_str)
        .find_map(workspace_metadata_from_key);
    let session_usage =
        snapshot
            .session
            .and_then(|raw| match serde_json::from_str::<Reading>(raw.get()) {
                Ok(v) => Some(v),
                Err(_) => {
                    scanned.rejections.record(Rejection::MalformedRecord);
                    None
                }
            });
    let side_model = companion(path, "grok-session-model", &mut scanned);
    let model = session_usage.as_ref().and_then(Reading::model).or_else(|| {
        side_model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
    });
    let updated = timestamp(snapshot.updated_at.as_ref())
        .or_else(|| timestamp(session_usage.as_ref()?.updated_at.as_ref()))
        .or_else(|| timestamp(meta.get("updatedAtMs")))
        .or_else(|| timestamp(meta.get("updatedAt")));
    let mut seen = std::collections::HashSet::new();
    let mut total = TokenBreakdown::default();
    let mut by_model = HashMap::new();
    let split_session = session_usage
        .as_ref()
        .is_some_and(|s| s.usage.model_usage.as_ref().is_some_and(|m| !m.is_empty()));
    if snapshot.turns.is_empty() && snapshot.session.is_none() {
        scanned.rejections.record(Rejection::MalformedRecord);
    }
    for (index, raw) in snapshot.turns.into_iter().enumerate() {
        let Ok(turn) = serde_json::from_str::<Reading>(raw.get()) else {
            scanned.rejections.record(Rejection::MalformedRecord);
            continue;
        };
        let rows = match completion::model_rows(&turn.usage, turn.model().or(model)) {
            Ok(Some(rows)) => rows,
            Ok(None) => continue,
            Err(reason) => {
                scanned.rejections.record(reason);
                continue;
            }
        };
        let Some(time) = timestamp(turn.ended_at.as_ref())
            .or_else(|| timestamp(turn.started_at.as_ref()))
            .or(updated)
        else {
            scanned.rejections.record(Rejection::MissingTimestamp);
            continue;
        };
        let identity = match (
            turn.turn_id.as_deref().filter(|s| !s.is_empty()),
            turn.turn_number,
        ) {
            (Some(id), _) => format!("id:{id}"),
            (_, Some(n)) => format!("number:{n}"),
            _ => format!("index:{index}"),
        };
        if !seen.insert(crate::records::dedup_hash_str(&identity)) {
            continue;
        }
        for (i, row) in rows.into_iter().enumerate() {
            let Some(next) = total
                .checked_add(&row.tokens)
                .filter(|sum| sum.checked_total().is_some())
            else {
                scanned.rejections.record(Rejection::MalformedRecord);
                continue;
            };
            total = next;
            if split_session {
                let used = by_model
                    .entry(row.model.clone())
                    .or_insert_with(TokenBreakdown::default);
                *used = used
                    .checked_add(&row.tokens)
                    .expect("model is a subset of checked total");
            }
            scanned
                .messages
                .push(record(session, &identity, row, time, i == 0));
        }
    }

    if let Some(reading) = session_usage.as_ref() {
        let rows = completion::model_rows(&reading.usage, model);
        match rows {
            Ok(Some(rows)) => {
                let had_turns = !scanned.messages.is_empty();
                let mut residuals = Vec::new();
                let mut conflict = false;
                for mut row in rows {
                    let used = if split_session {
                        by_model.remove(&row.model).unwrap_or_default()
                    } else {
                        std::mem::take(&mut total)
                    };
                    if !subtract(&mut row.tokens, &used) {
                        conflict = true;
                        break;
                    }
                    if row.tokens.total() == 0 {
                        continue;
                    }
                    if had_turns {
                        row.calls = None;
                    }
                    residuals.push(row);
                }
                if conflict || !by_model.is_empty() {
                    scanned.rejections.record(Rejection::MalformedRecord);
                } else if !residuals.is_empty() {
                    if let Some(time) = updated {
                        for (index, row) in residuals.into_iter().enumerate() {
                            scanned.messages.push(record(
                                session,
                                "session",
                                row,
                                time,
                                !had_turns && index == 0,
                            ));
                        }
                    } else {
                        scanned.rejections.record(Rejection::MissingTimestamp);
                    }
                }
            }
            Ok(None) => {}
            Err(reason) => scanned.rejections.record(reason),
        }
    }
    if let Some(workspace) = workspace {
        for message in &mut scanned.messages {
            message.set_workspace(Some(workspace.key.clone()), Some(workspace.label.clone()));
        }
    }
    Ok(scanned)
}

fn subtract(sum: &mut TokenBreakdown, used: &TokenBreakdown) -> bool {
    sum.input -= used.input;
    sum.output -= used.output;
    sum.reasoning -= used.reasoning;
    sum.cache_read -= used.cache_read;
    sum.cache_write -= used.cache_write;
    [
        sum.input,
        sum.output,
        sum.reasoning,
        sum.cache_read,
        sum.cache_write,
    ]
    .iter()
    .all(|v| *v >= 0)
}

fn record(session: &str, identity: &str, row: ModelUsage, time: i64, first: bool) -> UsageRecord {
    let key =
        crate::records::dedup_hash_str(&format!("grok:{session:?}:{identity:?}:{}", row.model));
    let mut msg =
        UsageRecord::new_with_dedup(row.model, "xai", session, time, row.tokens, 0.0, Some(key));
    msg.is_aggregate = row.calls != Some(1);
    msg.message_count = row.calls.unwrap_or(0);
    msg.is_turn_start = first;
    msg
}

pub(super) fn clock(path: &Path) -> SessionParseResult<Option<(String, i64)>> {
    if is_companion(path)? {
        return Ok(None);
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Clock {
        #[serde(alias = "session_id")]
        session_id: Option<String>,
        #[serde(alias = "updated_at")]
        updated_at: Option<Value>,
        session: Option<Value>,
    }
    let file = std::fs::File::open(path)
        .map_err(|e| SessionParseError::at_path(path, "read Grok snapshot clock", e))?;
    let clock: Clock = serde_json::from_reader(std::io::BufReader::new(file))
        .map_err(|e| SessionParseError::at_path(path, "decode Grok snapshot clock", e))?;
    let meta = metadata(path, &mut ScannedInput::default());
    let session = session_id(clock.session_id.as_deref(), &meta, path)?;
    let time = timestamp(clock.updated_at.as_ref())
        .or_else(|| timestamp(clock.session.as_ref()?.get("updatedAt")))
        .or_else(|| timestamp(meta.get("updatedAtMs")))
        .or_else(|| timestamp(meta.get("updatedAt")))
        .unwrap_or_default();
    Ok(Some((session.to_owned(), time)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acquisition::test_support::parse_all_messages_with_health_with_settings;
    use serde_json::json;

    #[test]
    fn snapshots_reconcile_rollups_and_legacy_mirrors_across_cold_and_warm_scans() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let primary = root.join(".grok/agent-host/sessions/probe");
        let legacy = root.join(".grok/sessions/work/probe");
        let extra = root.join("import/probe");
        for path in [&primary, &legacy, &extra] {
            std::fs::create_dir_all(path).unwrap()
        }
        let usage = json!({"inputTokens":100,"cachedReadTokens":20,"outputTokens":10,"reasoningTokens":2,"totalTokens":110,"modelCalls":1});
        let mut first = usage.clone();
        first["turnId"] = json!("a");
        first["endedAt"] = json!("2026-12-03T01:02:03Z");
        let mut snapshot =
            json!({"sessionId":"probe","updatedAt":"2026-12-03T02:00:00Z","turns":[first]});
        std::fs::write(primary.join("usage.json"), snapshot.to_string()).unwrap();
        std::fs::write(primary.join("grok-session-model"), "grok-4.5").unwrap();
        snapshot["updatedAt"] = json!("2026-12-04T02:00:00Z");
        snapshot["session"] = json!({"inputTokens":120,"cachedReadTokens":20,"outputTokens":15,"reasoningTokens":2,"totalTokens":135,"modelCalls":2,"costUsd":99});
        std::fs::write(extra.join("usage.json"), snapshot.to_string()).unwrap();
        std::fs::write(extra.join("grok-session-model"), "grok-4.5").unwrap();
        std::fs::write(extra.join("meta.json"), r#"{"workspacePaths":["/work/a"]}"#).unwrap();
        let row = json!({"params":{"sessionId":"probe","modelId":"grok-4.5",
            "update":{"sessionUpdate":"turn_completed","promptId":"prompt","usage":usage},
            "_meta":{"agentTimestampMs":1790900001000i64}}});
        std::fs::write(legacy.join("updates.jsonl"), row.to_string()).unwrap();
        std::fs::write(legacy.join("usage.json"), "not agent-host").unwrap();
        let mut settings = crate::scanner::ScannerSettings::default();
        settings
            .extra_scan_paths
            .insert(crate::ClientId::Grok, vec![extra.clone()]);
        let scan = || {
            parse_all_messages_with_health_with_settings(
                root.to_str().unwrap(),
                &["grok".into()],
                None,
                &settings,
            )
            .unwrap()
        };
        for _ in 0..2 {
            let (messages, health) = scan();
            assert!(health.is_empty(), "{health:?}");
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[0].tokens.input, 80);
            assert_eq!(messages[0].tokens.output, 8);
            assert_eq!(messages[0].workspace_key.as_deref(), Some("/work/a"));
            assert_eq!(messages[1].tokens.total(), 25);
            assert_eq!(messages[1].cost, 0.0);
            assert!(messages[1].is_aggregate);
        }
        std::fs::write(
            extra.join("meta.json"),
            r#"{"workspacePath":"/other/work"}"#,
        )
        .unwrap();
        assert_eq!(scan().0[0].workspace_key.as_deref(), Some("/other/work"));
    }

    #[test]
    fn per_model_calls_keep_one_turn_and_invalid_rows_are_diagnosed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.json");
        let snapshot = json!({"sessionId":"s","updatedAt":"2026-12-03T02:00:00Z","turns":[
            {"modelUsage":{"a":{"inputTokens":10,"modelCalls":1},"b":{"outputTokens":20,"modelCalls":2}}},
            {"inputTokens":1,"cachedReadTokens":3,"modelId":"a"}
        ]});
        std::fs::write(&path, snapshot.to_string()).unwrap();
        let scan = parse(&path).unwrap();
        assert_eq!(scan.messages.len(), 2);
        assert_eq!(scan.rejections.total(), 1);
        assert!(scan.messages[0].is_turn_start && !scan.messages[0].is_aggregate);
        assert!(!scan.messages[1].is_turn_start && scan.messages[1].is_aggregate);
        std::fs::write(dir.path().join("updates.jsonl"), "").unwrap();
        assert!(parse(&path).unwrap().messages.is_empty());
    }
}
