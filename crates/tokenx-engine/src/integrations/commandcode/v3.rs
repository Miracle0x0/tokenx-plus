//! Keep only tree edges and usage evidence. Prompt and reply text is never retained.
use crate::input_health::{InputFailure, RecordRejectionReason as Rejection, ScannedInput};
use crate::records::{
    error::{SessionParseError, SessionParseResult},
    utils::parse_timestamp_str,
    workspace_metadata_from_key, UsageRecord,
};
use crate::TokenBreakdown;
use serde::Deserialize;
use std::{collections::HashMap, path::Path};

#[derive(Deserialize)]
pub(super) struct Header {
    #[serde(rename = "type")]
    pub kind: String,
    pub version: u32,
    id: Option<String>,
    cwd: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry<'a> {
    id: String,
    parent_id: Option<String>,
    model: Option<String>,
    timestamp: Option<String>,
    #[serde(borrow)]
    message: Option<Message<'a>>,
    #[serde(borrow)]
    usage: Option<&'a serde_json::value::RawValue>,
}

#[derive(Deserialize)]
struct Message<'a> {
    role: String,
    #[serde(borrow)]
    content: Option<&'a serde_json::value::RawValue>,
}

#[derive(Deserialize)]
struct ContentKind<'a> {
    #[serde(rename = "type")]
    kind: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    cache_read_tokens: Option<i64>,
    cache_write_tokens: Option<i64>,
}

impl Usage {
    fn tokens(self) -> Result<TokenBreakdown, Rejection> {
        let prompt = self.input_tokens.unwrap_or(0);
        let output = self.output_tokens.unwrap_or(0);
        let cache_read = self.cache_read_tokens.unwrap_or(0);
        let cache_write = self.cache_write_tokens.unwrap_or(0);
        if [prompt, output, cache_read, cache_write]
            .into_iter()
            .any(|v| v < 0)
            || prompt.checked_add(output).is_none()
            || cache_read > prompt
            || cache_write > prompt - cache_read
        {
            return Err(Rejection::MalformedRecord);
        }
        Ok(TokenBreakdown {
            input: prompt - cache_read - cache_write,
            output,
            cache_read,
            cache_write,
            ..Default::default()
        })
    }
}

enum Event {
    Prompt,
    Response(i64, u64, TokenBreakdown),
    Other,
}
struct Node {
    parent: Option<usize>,
    model: Option<String>,
    event: Event,
}

fn event(entry: &Entry<'_>) -> Result<Event, Rejection> {
    let Some(message) = &entry.message else {
        return Ok(Event::Other);
    };
    if message.role == "user" {
        if let Some(raw) = message.content.filter(|raw| raw.get().starts_with('[')) {
            let parts = serde_json::from_str::<Vec<ContentKind>>(raw.get())
                .map_err(|_| Rejection::MalformedRecord)?;
            if parts.iter().any(|p| p.kind == Some("tool_result")) {
                return Ok(Event::Other);
            }
        }
        return Ok(Event::Prompt);
    }
    if message.role != "assistant" {
        return Ok(Event::Other);
    }
    let Some(usage) = entry.usage else {
        return Ok(Event::Other);
    };
    let tokens = serde_json::from_str::<Usage>(usage.get())
        .map_err(|_| Rejection::MalformedRecord)?
        .tokens()?;
    if tokens.total() == 0 {
        return Ok(Event::Other);
    }
    let stamp = entry
        .timestamp
        .as_deref()
        .and_then(parse_timestamp_str)
        .filter(|t| *t > 0)
        .ok_or(Rejection::MissingTimestamp)?;
    let key = crate::records::dedup_hash_str(&format!("commandcode:v3:{}:{stamp}", entry.id));
    Ok(Event::Response(stamp, key, tokens))
}

pub(super) fn parse(
    path: &Path,
    header: Header,
    lines: impl Iterator<Item = std::io::Result<String>>,
) -> SessionParseResult<ScannedInput> {
    let session = header.id.as_deref().unwrap_or_default().trim();
    if session.is_empty() {
        return Err(SessionParseError::invalid(
            "validate Command Code header",
            "missing session id",
        ));
    }
    let mut scanned = ScannedInput::default();
    let mut nodes = Vec::new();
    let mut indices = HashMap::new();
    let mut broken = false;
    for line in lines {
        let line = match line {
            Ok(line) => line,
            Err(err) => {
                scanned.interrupted = Some(InputFailure::from(&SessionParseError::at_path(
                    path,
                    "read Command Code v3",
                    err,
                )));
                break;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let entry = match serde_json::from_str::<Entry>(&line) {
            Ok(entry) if !entry.id.trim().is_empty() => entry,
            _ => {
                scanned.rejections.record(Rejection::MalformedRecord);
                continue;
            }
        };
        let parent = match entry
            .parent_id
            .as_deref()
            .filter(|p| !p.is_empty() && *p != session)
        {
            None => None,
            Some(id) => match indices.get(id) {
                Some(&index) => Some(index),
                None => {
                    broken = true;
                    None
                }
            },
        };
        let event = match event(&entry) {
            Ok(event) => event,
            Err(reason) => {
                scanned.rejections.record(reason);
                Event::Other
            }
        };
        if indices.insert(entry.id, nodes.len()).is_some() {
            broken = true;
        }
        nodes.push(Node {
            parent,
            model: entry.model,
            event,
        });
    }
    drop(indices);
    // A missing parent cannot prove that earlier recorded calls were abandoned.
    // Keep those calls visible, diagnose the broken tree and retry on the next scan.
    if broken {
        scanned.interrupted = Some(InputFailure::new(
            "validate Command Code branch",
            "missing or duplicate entry identity",
        ));
    } else {
        let mut next = nodes.len().checked_sub(1);
        for (i, node) in nodes.iter_mut().enumerate().rev() {
            if Some(i) == next {
                next = node.parent;
            } else {
                node.event = Event::Other;
                node.model = None;
            }
        }
    }
    let workspace = header.cwd.as_deref().and_then(workspace_metadata_from_key);
    let mut current_model = None;
    let mut prompt = false;
    for node in nodes {
        if let Some(model) = node.model.filter(|m| !m.trim().is_empty()) {
            current_model = Some(model);
        }
        let (timestamp, id, tokens) = match node.event {
            Event::Prompt => {
                prompt = true;
                continue;
            }
            Event::Other => continue,
            Event::Response(stamp, id, tokens) => (stamp, id, tokens),
        };
        let Some(raw) = current_model.as_deref().map(str::trim) else {
            scanned.rejections.record(Rejection::MissingModel);
            continue;
        };
        let provider = crate::provider_identity::observed_provider_id("", raw);
        let mut record =
            UsageRecord::new_with_dedup(raw, provider, session, timestamp, tokens, 0.0, Some(id));
        record.is_turn_start = std::mem::take(&mut prompt);
        if let Some(workspace) = &workspace {
            record.set_workspace(Some(workspace.key.clone()), Some(workspace.label.clone()))
        }
        scanned.messages.push(record);
    }
    Ok(scanned)
}
