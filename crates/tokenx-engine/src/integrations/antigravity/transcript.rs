use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use serde::Deserialize;

use crate::input_health::{InputFailure, RecordRejectionReason, ScannedInput};
use crate::records::error::{SessionParseError, SessionParseResult};
use crate::records::{dedup_hash_str, utils::parse_timestamp_str, UsageRecord};
use crate::{provider_identity, TokenBreakdown};

// <session>/.system_generated/logs/transcript{,_full}.jsonl
pub(super) fn session_name(path: &Path) -> Option<&OsStr> {
    path.ancestors().nth(3)?.file_name()
}

#[derive(Deserialize)]
struct Step {
    #[serde(rename = "type")]
    kind: String,
    source: Option<String>,
    step_index: Option<u64>,
    created_at: Option<String>,
    model: Option<String>,
    #[serde(default)]
    input_tokens: i64,
    #[serde(default)]
    cache_read_tokens: i64,
    #[serde(default)]
    output_tokens: i64,
}

#[derive(Default)]
struct TranscriptTurns {
    inputs: HashSet<u64>,
    replies: HashSet<u64>,
    pending: bool,
}

fn parse_step(
    line: &[u8],
    session: &str,
    turns: &mut TranscriptTurns,
) -> Result<Option<UsageRecord>, RecordRejectionReason> {
    let step: Step =
        serde_json::from_slice(line).map_err(|_| RecordRejectionReason::MalformedRecord)?;
    if step.kind == "USER_INPUT" && step.source.as_deref() == Some("USER_EXPLICIT") {
        if step
            .step_index
            .is_none_or(|index| turns.inputs.insert(index))
        {
            turns.pending = true;
        }
        return Ok(None);
    }
    if step.kind != "PLANNER_RESPONSE" || step.source.as_deref() != Some("MODEL") {
        return Ok(None);
    }
    // The log records uncached input and inclusive output. Its thinking text
    // carries no separate counter, so all generated tokens stay in output.
    let tokens = TokenBreakdown {
        input: step.input_tokens,
        cache_read: step.cache_read_tokens,
        output: step.output_tokens,
        ..Default::default()
    };
    match crate::finalization::positive_token_total(&tokens) {
        None => return Err(RecordRejectionReason::InvalidUsageRecord),
        Some(0) => return Ok(None),
        Some(_) => {}
    }
    let step_index = step
        .step_index
        .ok_or(RecordRejectionReason::MalformedRecord)?;
    let model = step
        .model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .ok_or(RecordRejectionReason::MissingModel)?;
    let timestamp = step
        .created_at
        .as_deref()
        .and_then(parse_timestamp_str)
        .filter(|ms| *ms > 0 && jiff::Timestamp::from_millisecond(*ms).is_ok())
        .ok_or(RecordRejectionReason::MissingTimestamp)?;
    if !turns.replies.insert(step_index) {
        return Ok(None);
    }
    let mut record = UsageRecord::new_with_dedup(
        model,
        provider_identity::observed_provider_id("", model),
        session,
        timestamp,
        tokens,
        0.0,
        Some(dedup_hash_str(&format!(
            "antigravity-step:{session}:{step_index}"
        ))),
    );
    record.is_turn_start = std::mem::take(&mut turns.pending);
    Ok(Some(record))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubagentEntry {
    conversation_id: String,
    subagent_descriptor: SubagentDescriptor,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubagentDescriptor {
    type_name: Option<String>,
}

fn read_child_session(session: &str, path: &Path) -> Result<super::ChildSession, InputFailure> {
    let file = File::open(path)
        .map_err(|e| InputFailure::new("open Antigravity subagent descriptor", e.to_string()))?;
    let entry: SubagentEntry = serde_json::from_reader(BufReader::new(file)).map_err(|error| {
        InputFailure::new("read Antigravity subagent descriptor", error.to_string())
    })?;
    if entry.conversation_id != session {
        return Err(InputFailure::new(
            "identify Antigravity subagent",
            "descriptor conversationId differs from the child session",
        ));
    }
    Ok(super::ChildSession::new(
        entry.subagent_descriptor.type_name.as_deref(),
    ))
}

pub(super) fn parse(path: &Path, descriptor: Option<&Path>) -> SessionParseResult<ScannedInput> {
    let session = session_name(path)
        .and_then(OsStr::to_str)
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            SessionParseError::invalid(
                "read Antigravity transcript session",
                "expected a UTF-8 session directory",
            )
        })?;
    let file = File::open(path)
        .map_err(|err| SessionParseError::new("open Antigravity transcript", err))?;
    let mut reader = BufReader::new(file);
    let mut scanned = ScannedInput::default();
    let child = match descriptor
        .map(|path| read_child_session(session, path))
        .transpose()
    {
        Ok(child) => child,
        Err(failure) => {
            scanned.interrupted = Some(failure);
            None
        }
    };
    let mut line = Vec::new();
    let mut turns = TranscriptTurns::default();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) if line.iter().all(u8::is_ascii_whitespace) => continue,
            Ok(_) => match parse_step(&line, session, &mut turns) {
                Ok(Some(mut record)) => {
                    if let Some(child) = &child {
                        child.attribute(&mut record);
                    }
                    scanned.messages.push(record);
                }
                Ok(None) => {}
                Err(reason) => scanned.rejections.record(reason),
            },
            Err(error) => {
                scanned.interrupted = Some(InputFailure::new(
                    "read Antigravity transcript",
                    error.to_string(),
                ));
                break;
            }
        }
    }
    Ok(scanned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn transcript_counts_recorded_steps_and_reports_bad_rows() {
        let root = tempfile::tempdir().unwrap();
        let logs = root.path().join("session/.system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let path = logs.join("transcript.jsonl");
        let good = json!({
            "type": "PLANNER_RESPONSE", "source": "MODEL", "step_index": 1,
            "model": "gemini-4-neon-medium", "created_at": "2026-11-01T00:01:02Z",
            "input_tokens": 5, "cache_read_tokens": 7, "output_tokens": 3
        });
        let mut negative = good.clone();
        negative["cache_read_tokens"] = json!(-1);
        let mut overflow = good.clone();
        overflow["output_tokens"] = json!(i64::MAX);
        let mut untimed = good.clone();
        untimed["created_at"] = json!(null);
        let mut unnamed = good.clone();
        unnamed["model"] = json!(" ");
        let mut outside_calendar = good.clone();
        outside_calendar["created_at"] = json!(i64::MAX.to_string());
        let zero = json!({"type": "PLANNER_RESPONSE", "source": "MODEL", "step_index": 1});
        let user = json!({"type": "USER_INPUT", "source":"USER_EXPLICIT", "input_tokens":80});
        let lines = [
            user,
            negative,
            overflow,
            untimed,
            unnamed,
            outside_calendar,
            zero,
            good,
        ]
        .map(|row| row.to_string());
        std::fs::write(&path, format!("{{bad json\n{}", lines.join("\n"))).unwrap();
        let scanned = parse(&path, None).unwrap();
        assert_eq!(scanned.rejections.total(), 6);
        let [record] = scanned.messages.as_slice() else {
            panic!("expected the valid planner response")
        };
        assert_eq!(record.tokens.total(), 15);
        assert_eq!(record.raw_model_id.as_ref(), "gemini-4-neon-medium");
        assert_eq!(record.session_id.as_ref(), "session");
        assert!(record.is_turn_start);
        assert!(scanned.interrupted.is_none());
    }
}
