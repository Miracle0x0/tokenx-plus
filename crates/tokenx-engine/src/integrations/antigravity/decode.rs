//! The Antigravity CLI and IDE extension store generation history in SQLite.
//! Usage and planner-step metadata are protobuf blobs.
//!
//! The field numbers below were reverse-engineered upstream from real
//! Antigravity CLI conversation databases and ported here as a narrow decoder.
//! They were cross-checked against successful records where token buckets move
//! consistently across turns (`output + reasoning` tracks total generated
//! tokens, and `cache_read` appears once a cached prefix exists). This is not an
//! official schema contract; if Antigravity changes the protobuf layout, this
//! parser should be updated from a real database sample or replaced with an
//! official `.proto` decoder.
//!
//! Parsed fields:
//!
//! - `gen_metadata.data #1`: chat model message
//!   - `#4`: usage message
//!     - `#1`: model enum (not a token count)
//!     - `#2`: newly processed input tokens
//!     - `#3`: total generated tokens, including reasoning
//!     - `#4`: cache-write tokens
//!     - `#5`: cache-read tokens
//!     - `#9`: reasoning tokens
//!     - `#10`: output text tokens
//!     - `#11`: response id used for deduplication
//!   - `#19`: backend model label
//!   - `#21`: user-visible model label, for example `Gemini 3.5 Flash (Medium)`
//! - `trajectory_metadata_blob.data #1 #1`: workspace file URI
//! - `trajectory_metadata_blob.data #2`: created timestamp
//! - Trajectory fields 5 (parent conversation), 8 (subagent spec) and 17
//!   (nesting depth) identify children. Spec field 1 is the stable type name.
//! - `steps.metadata #3`: step source (4 for explicit user input, 2 for model).
//!   Step type 14 identifies user input.
//! - `steps.metadata` for planner responses (type 15): `#1` is the step time,
//!   `#9.#11` the response ID, and `#20.#3` the generation index.
//!
//! Boundary behavior: rows with all usage buckets equal to zero are ignored, so
//! failed generations with no billable usage do not create usage rows. Failed
//! generations with non-zero usage are still counted, because providers can
//! bill failed requests. Known display labels are canonicalized. An unknown
//! non-empty display label, or field `#19` when `#21` is absent, is retained as
//! the raw model identity instead of discarding otherwise valid usage. Rows
//! without a response ID use session, index and payload identity so that
//! independently appended generations at the same index remain distinct.

use crate::input_health::{InputFailure, RecordRejectionReason, RejectionSummary, ScannedInput};
use crate::records::error::{SessionParseError, SessionParseResult};
use crate::records::utils::open_readonly_sqlite;
use crate::records::{normalize_workspace_key, workspace_label_from_key, UsageRecord};
use crate::{provider_identity, TokenBreakdown};
use rusqlite::{Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub(crate) fn response_dedup_key(response_id: &str) -> u64 {
    crate::records::dedup_hash_str(&format!("antigravity:{response_id}"))
}

pub fn parse_database(path: &Path) -> SessionParseResult<ScannedInput> {
    let mut conn = open_readonly_sqlite(path)?;
    let conn = conn
        .transaction()
        .map_err(|error| SessionParseError::new("start Antigravity history snapshot", error))?;
    let session_id = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.trim().is_empty())
        .ok_or_else(|| {
            SessionParseError::invalid(
                "validate Antigravity database path",
                "database filename must contain a UTF-8 session id",
            )
        })?
        .to_string();
    let mut scanned = ScannedInput::default();
    let mut steps = ConversationSteps::default();
    if let Err(error) = steps.read(&conn, &mut scanned.rejections) {
        scanned.interrupted = Some(InputFailure::new(
            "read Antigravity planner steps",
            error.to_string(),
        ));
    }
    let meta = read_trajectory_meta(&conn).unwrap_or_else(|error| {
        scanned.interrupted = Some(InputFailure::new(
            "read Antigravity trajectory metadata",
            error.to_string(),
        ));
        TrajectoryMeta::default()
    });

    let mut stmt = conn
        .prepare("SELECT data, idx FROM gen_metadata ORDER BY idx")
        .map_err(|error| SessionParseError::new("prepare Antigravity usage query", error))?;
    let mut rows = stmt
        .query([])
        .map_err(|error| SessionParseError::new("execute Antigravity usage query", error))?;

    let mut seen_keys = HashSet::new();
    let mut unindexed = HashMap::<u64, usize>::new();
    let mut accepted = GenerationIndex::default();
    let mut row_index = 0usize;
    loop {
        let row = match rows.next() {
            Ok(Some(row)) => row,
            Ok(None) => break,
            Err(error) => {
                scanned.interrupted = Some(InputFailure::new(
                    "step Antigravity usage query",
                    format!("{} after row {row_index}: {error}", path.display()),
                ));
                break;
            }
        };
        row_index += 1;
        let (blob, idx) = match (row.get_ref(0), row.get::<_, Option<i64>>(1)) {
            (Ok(rusqlite::types::ValueRef::Blob(blob)), Ok(idx)) => (blob, idx),
            _ => {
                scanned
                    .rejections
                    .record(RecordRejectionReason::MalformedRecord);
                continue;
            }
        };
        let recorded_time = |response| steps.times.lookup(response, idx).or(meta.created);
        match parse_gen_metadata(blob, &session_id, recorded_time, &mut seen_keys) {
            Ok(Some(mut message)) => {
                let response = message.dedup_key;
                if response.is_none() {
                    let payload = crate::records::dedup_hash_bytes(blob);
                    // Without an index, preserve repeated identical calls within
                    // each database while matching their copies across roots.
                    let occurrence = if idx.is_none() {
                        let count = unindexed.entry(payload).or_default();
                        *count += 1;
                        *count
                    } else {
                        0
                    };
                    let key = crate::records::dedup_hash_str(&format!(
                        "antigravity-generation:{session_id}:{idx:?}:{payload}:{occurrence}"
                    ));
                    if !seen_keys.insert(key) {
                        continue;
                    }
                    message.dedup_key = Some(key);
                }
                accepted.insert(response, idx, scanned.messages.len());
                message.set_workspace(meta.workspace_key.clone(), meta.workspace_label.clone());
                if let Some(child) = &meta.child {
                    child.attribute(&mut message);
                }
                scanned.messages.push(message);
            }
            Ok(None) => {}
            Err(error) => {
                let reason = match error.operation() {
                    "validate Antigravity usage row" => RecordRejectionReason::MissingModel,
                    "date Antigravity generation" => RecordRejectionReason::MissingTimestamp,
                    _ => RecordRejectionReason::MalformedRecord,
                };
                scanned.rejections.record(reason);
            }
        }
    }
    steps.mark_turns(&accepted, &mut scanned.messages);
    Ok(scanned)
}

fn parse_gen_metadata(
    blob: &[u8],
    session_id: &str,
    recorded_time: impl FnOnce(Option<u64>) -> Option<i64>,
    seen_keys: &mut HashSet<u64>,
) -> SessionParseResult<Option<UsageRecord>> {
    let chat_model = message_field(blob, 1).ok_or_else(|| {
        SessionParseError::invalid(
            "decode Antigravity usage protobuf",
            "gen_metadata row is missing chat model field 1",
        )
    })?;
    let fields = chat_model_fields(chat_model);
    let usage = fields.usage.ok_or_else(|| {
        SessionParseError::invalid(
            "decode Antigravity usage protobuf",
            "chat model row is missing usage field 4",
        )
    })?;
    let dedup_key = string_field(usage, 11)
        .filter(|text| !text.trim().is_empty())
        .map(response_dedup_key);
    if dedup_key.is_some_and(|key| seen_keys.contains(&key)) {
        return Ok(None);
    }

    let to_i64 = |field: &str, value: u64| {
        i64::try_from(value).map_err(|_| {
            SessionParseError::invalid(
                "decode Antigravity usage protobuf",
                format!("{field} token count exceeds i64::MAX"),
            )
        })
    };
    let input = to_i64("input", varint_field(usage, 2).unwrap_or(0))?;
    let cache_write = to_i64("cache write", varint_field(usage, 4).unwrap_or(0))?;
    let cache_read = to_i64("cache read", varint_field(usage, 5).unwrap_or(0))?;
    let reasoning = to_i64("reasoning", varint_field(usage, 9).unwrap_or(0))?;
    let response_output = to_i64("output", varint_field(usage, 10).unwrap_or(0))?;
    // Protobuf scalar defaults may omit the response-output component. The
    // recorded inclusive total then establishes it without estimating tokens.
    let output = match (response_output, varint_field(usage, 3)) {
        (0, Some(total)) if total > 0 => to_i64("total output", total)?
            .checked_sub(reasoning)
            .filter(|output| *output >= 0)
            .ok_or_else(|| {
                SessionParseError::invalid(
                    "decode Antigravity usage protobuf",
                    "reasoning tokens exceed the recorded output total",
                )
            })?,
        _ => response_output,
    };
    let tokens = TokenBreakdown {
        input,
        output,
        cache_read,
        cache_write,
        cache_write_1h: 0,
        reasoning,
    };
    let token_total = tokens.checked_total().ok_or_else(|| {
        SessionParseError::invalid(
            "decode Antigravity usage protobuf",
            "usage token total exceeds i64::MAX",
        )
    })?;
    if token_total == 0 {
        return Ok(None);
    }
    let timestamp = fields
        .generation
        .and_then(|gen| message_field(gen, 4))
        .and_then(proto_timestamp_ms)
        .filter(|ms| *ms > 0)
        .or_else(|| recorded_time(dedup_key))
        .filter(|ms| jiff::Timestamp::from_millisecond(*ms).is_ok())
        .ok_or_else(|| {
            SessionParseError::invalid(
                "date Antigravity generation",
                "no recorded generation, step or session timestamp",
            )
        })?;

    let raw_model = fields
        .display_model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .or_else(|| {
            fields
                .response_model
                .map(str::trim)
                .filter(|model| !model.is_empty())
        })
        .ok_or_else(|| {
            SessionParseError::invalid(
                "validate Antigravity usage row",
                "usage row has no non-empty display or backend model label",
            )
        })?;
    let model_id = fields
        .display_model
        .and_then(canonical_antigravity_display_model)
        .unwrap_or_else(|| raw_model.to_string());
    let provider_id = provider_identity::observed_provider_id("", &model_id);

    if let Some(key) = dedup_key {
        seen_keys.insert(key);
    }

    let mut record = UsageRecord::new_with_dedup(
        model_id,
        provider_id,
        session_id,
        timestamp,
        tokens,
        0.0,
        dedup_key,
    );
    record.raw_model_id = crate::records::intern::intern(raw_model);
    Ok(Some(record))
}

fn canonical_antigravity_display_model(display_model: &str) -> Option<String> {
    let (base, tier) = split_display_model(display_model)?;
    let parts = base.split_whitespace().collect::<Vec<_>>();

    match parts.as_slice() {
        [brand, version, family]
            if brand.eq_ignore_ascii_case("Gemini")
                && valid_version(version)
                && valid_optional_tier(tier)
                && matches_ignore_ascii_case(family, &["Pro", "Flash"]) =>
        {
            Some(format!(
                "gemini-{}-{}",
                version,
                family.to_ascii_lowercase()
            ))
        }
        [brand, family, version]
            if brand.eq_ignore_ascii_case("Claude")
                && valid_version(version)
                && valid_optional_claude_mode(tier)
                && matches_ignore_ascii_case(family, &["Opus", "Sonnet", "Haiku", "Fable"]) =>
        {
            Some(format!(
                "claude-{}-{}",
                family.to_ascii_lowercase(),
                version
            ))
        }
        [brand, size]
            if brand.eq_ignore_ascii_case("GPT-OSS")
                && valid_size_b(size)
                && tier.is_some_and(valid_tier) =>
        {
            Some(format!(
                "gpt-oss-{}-{}",
                size.to_ascii_lowercase(),
                tier.unwrap().to_ascii_lowercase()
            ))
        }
        _ => None,
    }
}

fn split_display_model(display_model: &str) -> Option<(&str, Option<&str>)> {
    let trimmed = display_model.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(without_close) = trimmed.strip_suffix(')') {
        let (base, tier) = without_close.rsplit_once(" (")?;
        let base = base.trim();
        let tier = tier.trim();
        if base.is_empty() || tier.is_empty() || tier.contains(['(', ')']) {
            return None;
        }
        return Some((base, Some(tier)));
    }

    if trimmed.contains(['(', ')']) {
        return None;
    }
    Some((trimmed, None))
}

fn valid_optional_tier(tier: Option<&str>) -> bool {
    tier.is_none_or(valid_tier)
}

fn valid_optional_claude_mode(mode: Option<&str>) -> bool {
    mode.is_none_or(|value| value.eq_ignore_ascii_case("Thinking"))
}

fn valid_tier(tier: &str) -> bool {
    matches_ignore_ascii_case(tier, &["Low", "Medium", "High"])
}

fn matches_ignore_ascii_case(value: &str, options: &[&str]) -> bool {
    options
        .iter()
        .any(|option| value.eq_ignore_ascii_case(option))
}

fn valid_version(version: &str) -> bool {
    let mut saw_digit = false;
    let mut previous_dot = false;
    for ch in version.chars() {
        if ch.is_ascii_digit() {
            saw_digit = true;
            previous_dot = false;
        } else if ch == '.' {
            if !saw_digit || previous_dot {
                return false;
            }
            previous_dot = true;
        } else {
            return false;
        }
    }
    saw_digit && !previous_dot
}

fn valid_size_b(size: &str) -> bool {
    let Some(number) = size.strip_suffix(['B', 'b']) else {
        return false;
    };
    !number.is_empty() && number.chars().all(|ch| ch.is_ascii_digit())
}

#[derive(Default)]
struct ChatModelFields<'a> {
    usage: Option<&'a [u8]>,
    generation: Option<&'a [u8]>,
    response_model: Option<&'a str>,
    display_model: Option<&'a str>,
}

fn chat_model_fields(chat_model: &[u8]) -> ChatModelFields<'_> {
    let mut fields = ChatModelFields::default();
    let mut reader = ProtoReader::new(chat_model);
    while let Some((field, wire)) = reader.next_field() {
        match (field, wire) {
            (4, Wire::Len(bytes)) => fields.usage = Some(bytes),
            (9, Wire::Len(bytes)) => fields.generation = Some(bytes),
            (19, Wire::Len(bytes)) => {
                if let Ok(response_model) = std::str::from_utf8(bytes) {
                    fields.response_model = Some(response_model);
                }
            }
            (21, Wire::Len(bytes)) => {
                if let Ok(display_model) = std::str::from_utf8(bytes) {
                    fields.display_model = Some(display_model);
                }
            }
            _ => {}
        }

        if fields.usage.is_some()
            && fields.generation.is_some()
            && fields.response_model.is_some()
            && fields.display_model.is_some()
        {
            break;
        }
    }
    fields
}

/// Both tables identify a generation by response ID or by index when the IDs agree.
#[derive(Default)]
struct GenerationIndex<T> {
    by_response: HashMap<u64, T>,
    by_index: HashMap<i64, (Option<u64>, T)>,
}

impl<T: Copy> GenerationIndex<T> {
    fn insert(&mut self, response: Option<u64>, index: Option<i64>, value: T) {
        if let Some(id) = response {
            self.by_response.insert(id, value);
        }
        if let Some(index) = index {
            self.by_index.insert(index, (response, value));
        }
    }

    fn lookup(&self, response: Option<u64>, index: Option<i64>) -> Option<T> {
        response
            .and_then(|id| self.by_response.get(&id).copied())
            .or_else(|| {
                let (other, value) = self.by_index.get(&index?)?;
                (response.is_none() || other.is_none() || *other == response).then_some(*value)
            })
    }
}

enum TurnStep {
    UserInput,
    ModelReply {
        response: Option<u64>,
        index: Option<i64>,
    },
}

#[derive(Default)]
struct ConversationSteps {
    times: GenerationIndex<i64>,
    turns: Vec<TurnStep>,
}

impl ConversationSteps {
    fn read(
        &mut self,
        conn: &Connection,
        rejections: &mut RejectionSummary,
    ) -> rusqlite::Result<()> {
        if !has_table(conn, "steps")? {
            return Ok(());
        }
        let mut query = conn.prepare(
            "SELECT step_type, metadata FROM steps
             WHERE step_type IN (14, 15) AND metadata IS NOT NULL ORDER BY idx",
        )?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let Ok(blob) = row.get_ref(1)?.as_blob() else {
                rejections.record(RecordRejectionReason::MalformedRecord);
                continue;
            };
            let source = varint_field(blob, 3);
            if row.get::<_, i64>(0)? == 14 {
                if source == Some(4) {
                    self.turns.push(TurnStep::UserInput);
                }
                continue;
            }
            let response = message_field(blob, 9)
                .and_then(|usage| string_field(usage, 11))
                .filter(|id| !id.trim().is_empty())
                .map(response_dedup_key);
            let index = message_field(blob, 20)
                .and_then(|meta| varint_field(meta, 3))
                .and_then(|i| i64::try_from(i).ok());
            if source == Some(2) {
                self.turns.push(TurnStep::ModelReply { response, index });
            }
            if let Some(stamp) = message_field(blob, 1) {
                if let Some(time) = proto_timestamp_ms(stamp).filter(|ms| *ms > 0) {
                    self.times.insert(response, index, time);
                } else {
                    rejections.record(RecordRejectionReason::MalformedRecord);
                }
            }
        }
        Ok(())
    }

    fn mark_turns(&self, accepted: &GenerationIndex<usize>, messages: &mut [UsageRecord]) {
        let mut pending = false;
        let mut seen = vec![false; messages.len()];
        for step in &self.turns {
            match *step {
                TurnStep::UserInput => pending = true,
                TurnStep::ModelReply { response, index } => {
                    if let Some(pos) = accepted.lookup(response, index) {
                        if !std::mem::replace(&mut seen[pos], true) {
                            messages[pos].is_turn_start = std::mem::take(&mut pending);
                        }
                    }
                }
            }
        }
    }
}

fn has_table(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
        [name],
        |row| row.get(0),
    )
}

#[derive(Default)]
struct TrajectoryMeta {
    child: Option<super::ChildSession>,
    created: Option<i64>,
    workspace_key: Option<String>,
    workspace_label: Option<String>,
}

fn read_trajectory_meta(conn: &Connection) -> rusqlite::Result<TrajectoryMeta> {
    if !has_table(conn, "trajectory_metadata_blob")? {
        return Ok(TrajectoryMeta::default());
    }
    conn.query_row(
        "SELECT data FROM trajectory_metadata_blob LIMIT 1",
        [],
        |row| Ok(decode_trajectory_meta(row.get_ref(0)?.as_blob()?)),
    )
    .optional()
    .map(Option::unwrap_or_default)
}

fn decode_trajectory_meta(blob: &[u8]) -> TrajectoryMeta {
    let mut first_workspace = None;
    let mut meta = TrajectoryMeta::default();
    let mut reader = ProtoReader::new(blob);
    while let Some((field, wire)) = reader.next_field() {
        match (field, wire) {
            (1, Wire::Len(folder)) if first_workspace.is_none() => first_workspace = Some(folder),
            (2, Wire::Len(stamp)) => meta.created = proto_timestamp_ms(stamp).filter(|ms| *ms > 0),
            (5, Wire::Len(parent))
                if std::str::from_utf8(parent).is_ok_and(|id| !id.trim().is_empty()) =>
            {
                meta.child.get_or_insert_with(Default::default);
            }
            (8, Wire::Len(spec)) => {
                meta.child = Some(super::ChildSession::new(string_field(spec, 1)))
            }
            (17, Wire::Varint(depth)) if depth > 0 => {
                meta.child.get_or_insert_with(Default::default);
            }
            _ => {}
        }
    }
    if let Some(path) = first_workspace
        .and_then(|folder| string_field(folder, 1))
        .and_then(file_uri_to_path)
    {
        meta.workspace_key = normalize_workspace_key(&path);
        meta.workspace_label = meta
            .workspace_key
            .as_deref()
            .and_then(workspace_label_from_key);
    }
    meta
}

fn proto_timestamp_ms(timestamp: &[u8]) -> Option<i64> {
    let seconds = i64::try_from(varint_field(timestamp, 1)?).ok()?;
    let nanos = i64::try_from(varint_field(timestamp, 2).unwrap_or(0)).ok()?;
    if !(0..=999_999_999).contains(&nanos) {
        return None;
    }
    seconds.checked_mul(1000)?.checked_add(nanos / 1_000_000)
}

fn file_uri_to_path(uri: &str) -> Option<String> {
    let decoded = percent_decode(uri.strip_prefix("file://")?);
    let bytes = decoded.as_bytes();
    if bytes.first() == Some(&b'/') {
        if bytes.len() >= 3 && bytes[2] == b':' {
            Some(decoded[1..].to_string())
        } else {
            Some(decoded)
        }
    } else {
        Some(format!("//{decoded}"))
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

enum Wire<'a> {
    Varint(u64),
    Len(&'a [u8]),
    Fixed,
}

struct ProtoReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> ProtoReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn read_varint(&mut self) -> Option<u64> {
        let mut result = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = *self.buf.get(self.pos)?;
            self.pos += 1;
            result |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(result);
            }
            shift += 7;
            if shift >= 64 {
                return None;
            }
        }
    }

    fn next_field(&mut self) -> Option<(u64, Wire<'a>)> {
        if self.pos >= self.buf.len() {
            return None;
        }
        let tag = self.read_varint()?;
        let field = tag >> 3;
        let wire = match tag & 0x7 {
            0 => Wire::Varint(self.read_varint()?),
            1 => {
                self.pos = self
                    .pos
                    .checked_add(8)
                    .filter(|pos| *pos <= self.buf.len())?;
                Wire::Fixed
            }
            2 => {
                let len = self.read_varint()? as usize;
                let end = self
                    .pos
                    .checked_add(len)
                    .filter(|pos| *pos <= self.buf.len())?;
                let bytes = &self.buf[self.pos..end];
                self.pos = end;
                Wire::Len(bytes)
            }
            5 => {
                self.pos = self
                    .pos
                    .checked_add(4)
                    .filter(|pos| *pos <= self.buf.len())?;
                Wire::Fixed
            }
            _ => return None,
        };
        Some((field, wire))
    }
}

fn message_field(buf: &[u8], field: u64) -> Option<&[u8]> {
    let mut reader = ProtoReader::new(buf);
    while let Some((found, wire)) = reader.next_field() {
        if found == field {
            if let Wire::Len(bytes) = wire {
                return Some(bytes);
            }
        }
    }
    None
}

fn varint_field(buf: &[u8], field: u64) -> Option<u64> {
    let mut reader = ProtoReader::new(buf);
    while let Some((found, wire)) = reader.next_field() {
        if found == field {
            if let Wire::Varint(value) = wire {
                return Some(value);
            }
        }
    }
    None
}

fn string_field(buf: &[u8], field: u64) -> Option<&str> {
    message_field(buf, field).and_then(|bytes| std::str::from_utf8(bytes).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{params, Connection};

    fn parse_database(path: &Path) -> Vec<UsageRecord> {
        super::parse_database(path).unwrap().messages
    }

    fn parse_gen_metadata(
        blob: &[u8],
        session_id: &str,
        session_timestamp: i64,
        seen_keys: &mut HashSet<u64>,
    ) -> Option<UsageRecord> {
        super::parse_gen_metadata(blob, session_id, |_| Some(session_timestamp), seen_keys).unwrap()
    }

    fn enc_varint(field: u64, value: u64) -> Vec<u8> {
        let mut out = encode_varint(field << 3);
        out.extend(encode_varint(value));
        out
    }

    fn enc_len(field: u64, payload: &[u8]) -> Vec<u8> {
        let mut out = encode_varint((field << 3) | 2);
        out.extend(encode_varint(payload.len() as u64));
        out.extend_from_slice(payload);
        out
    }

    fn encode_varint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                break;
            }
        }
        out
    }

    fn timestamp_message(seconds: u64, nanos: u64) -> Vec<u8> {
        let mut timestamp = Vec::new();
        timestamp.extend(enc_varint(1, seconds));
        timestamp.extend(enc_varint(2, nanos));
        timestamp
    }

    fn gen_metadata_with_model(
        response_id: &[u8],
        timestamp: Option<(u64, u64)>,
        response_model: &[u8],
        display_model: Option<&[u8]>,
    ) -> Vec<u8> {
        let mut usage = Vec::new();
        usage.extend(enc_varint(1, 1132));
        usage.extend(enc_varint(2, 500));
        usage.extend(enc_varint(3, 340));
        usage.extend(enc_varint(4, 125));
        usage.extend(enc_varint(5, 16000));
        usage.extend(enc_varint(9, 40));
        usage.extend(enc_varint(10, 300));
        usage.extend(enc_len(11, response_id));

        let mut chat_model = Vec::new();
        chat_model.extend(enc_len(4, &usage));
        if let Some((seconds, nanos)) = timestamp {
            let gen_time = enc_len(4, &timestamp_message(seconds, nanos));
            chat_model.extend(enc_len(9, &gen_time));
        }
        chat_model.extend(enc_len(19, response_model));
        if let Some(display_model) = display_model {
            chat_model.extend(enc_len(21, display_model));
        }
        enc_len(1, &chat_model)
    }

    fn gen_metadata_with_timestamp(response_id: &[u8], timestamp: Option<(u64, u64)>) -> Vec<u8> {
        gen_metadata_with_model(
            response_id,
            timestamp,
            b"gemini-3-flash-a",
            Some(b"Gemini 3.5 Flash (Medium)"),
        )
    }

    fn gen_metadata(response_id: &[u8]) -> Vec<u8> {
        gen_metadata_with_timestamp(response_id, None)
    }

    fn trajectory_meta() -> Vec<u8> {
        let workspace = enc_len(1, b"file:///C:/Users/Frank/obsidian-vault");
        let mut created = Vec::new();
        created.extend(enc_varint(1, 1_781_502_653));
        created.extend(enc_varint(2, 0));
        let mut blob = Vec::new();
        blob.extend(enc_len(1, &workspace));
        blob.extend(enc_len(2, &created));
        blob
    }

    #[test]
    fn copies_across_native_roots_keep_distinct_appends_at_the_same_index() {
        let home = tempfile::tempdir().unwrap();
        for (index, root) in ["antigravity-ide", "antigravity-insiders", "antigravity-acp"]
            .iter()
            .enumerate()
        {
            let dir = home.path().join(".gemini").join(root).join("conversations");
            std::fs::create_dir_all(&dir).unwrap();
            let db = Connection::open(dir.join("same.db")).unwrap();
            db.execute_batch("CREATE TABLE gen_metadata (idx integer, data blob); CREATE TABLE trajectory_metadata_blob(id text,data blob);").unwrap();
            db.execute(
                "INSERT INTO trajectory_metadata_blob VALUES ('main',?1)",
                params![trajectory_meta()],
            )
            .unwrap();
            db.execute(
                "INSERT INTO gen_metadata VALUES (0,?1),(1,?2),(NULL,?1),(NULL,?1)",
                params![
                    gen_metadata(b""),
                    gen_metadata_with_timestamp(b"", Some((1781000000 + index as u64, 0)))
                ],
            )
            .unwrap();
        }
        for _ in 0..2 {
            let (rows, health) = crate::acquisition::test_support::parse_all_messages_with_health(
                home.path().to_str().unwrap(),
                &["antigravity".into()],
                None,
            )
            .unwrap();
            assert!(health.is_empty(), "{health:?}");
            assert_eq!(rows.len(), 6);
        }
    }

    #[test]
    fn parses_tokens_model_and_workspace_from_db() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session-test.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE gen_metadata (idx integer, data blob, size integer);
             CREATE TABLE trajectory_metadata_blob (id text, data blob);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO gen_metadata (idx, data, size) VALUES (0, ?1, 0)",
            params![gen_metadata(b"resp-1")],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
            params![trajectory_meta()],
        )
        .unwrap();
        drop(conn);

        let messages = parse_database(&path);

        assert_eq!(messages.len(), 1);
        let message = &messages[0];
        assert_eq!(message.model_id.as_ref(), "gemini-3.5-flash");
        assert_eq!(message.provider_id.as_ref(), "google");
        assert_eq!(message.tokens.input, 500);
        assert_eq!(message.tokens.cache_write, 125);
        assert_eq!(message.tokens.cache_read, 16000);
        assert_eq!(message.tokens.output, 300);
        assert_eq!(message.tokens.reasoning, 40);
        assert_eq!(message.tokens.total(), 16965);
        assert_eq!(message.timestamp, 1_781_502_653_000);
        assert!(!message.is_turn_start);
        assert_eq!(
            message.workspace_key.as_deref(),
            Some("C:/Users/Frank/obsidian-vault")
        );
        assert_eq!(message.workspace_label.as_deref(), Some("obsidian-vault"));
    }

    #[test]
    fn invalid_blob_column_is_rejected_without_hiding_later_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session-mixed.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE gen_metadata (idx integer, data, size integer);
             CREATE TABLE trajectory_metadata_blob (id text, data blob);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO gen_metadata (idx, data, size) VALUES (0, ?1, 0)",
            params![gen_metadata(b"resp-before")],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO gen_metadata (idx, data, size) VALUES (1, 'not-a-blob', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO gen_metadata (idx, data, size) VALUES (2, ?1, 0)",
            params![gen_metadata(b"resp-after")],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
            params![trajectory_meta()],
        )
        .unwrap();
        drop(conn);

        let scanned = super::parse_database(&path).unwrap();

        assert_eq!(scanned.messages.len(), 2);
        assert_eq!(scanned.rejections.total(), 1);
        assert!(scanned.interrupted.is_none());
    }

    #[test]
    fn per_generation_timestamp_overrides_session_fallback() {
        let mut seen = HashSet::new();
        let message = parse_gen_metadata(
            &gen_metadata_with_timestamp(b"with-time", Some((1_781_000_000, 250_000_000))),
            "session",
            111_000,
            &mut seen,
        )
        .unwrap();

        assert_eq!(message.timestamp, 1_781_000_000_250);

        let mut seen_without_time = HashSet::new();
        let fallback_message = parse_gen_metadata(
            &gen_metadata(b"without-time"),
            "session",
            111_000,
            &mut seen_without_time,
        )
        .unwrap();
        assert_eq!(fallback_message.timestamp, 111_000);
    }

    #[test]
    fn planner_steps_date_generations_by_response_or_recorded_index() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("steps.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);
             CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, metadata BLOB);",
        )
        .unwrap();
        for (index, id) in [(5, "matched"), (9, ""), (11, "different"), (14, "later")] {
            conn.execute(
                "INSERT INTO gen_metadata VALUES (?1, ?2)",
                params![index, gen_metadata(id.as_bytes())],
            )
            .unwrap();
        }
        for (step, source) in [(0, 4), (2, 3), (4, 4), (10, 4)] {
            conn.execute(
                "INSERT INTO steps VALUES (?1, 14, ?2)",
                params![step, enc_varint(3, source)],
            )
            .unwrap();
        }
        for (step, index, id, seconds) in [
            (1, 9, "", 1_800_100_000),
            (3, 55, "matched", 1_800_000_000),
            (5, 11, "other", 1_800_150_000),
            (6, 55, "matched", 1_800_000_000),
            (7, 14, "later", 1_800_200_000),
        ] {
            let meta = [
                enc_len(1, &timestamp_message(seconds, 123000000)),
                enc_varint(3, 2),
                enc_len(9, &enc_len(11, id.as_bytes())),
                enc_len(20, &enc_varint(3, index)),
            ]
            .concat();
            conn.execute("INSERT INTO steps VALUES (?1, 15, ?2)", params![step, meta])
                .unwrap();
        }
        conn.execute("INSERT INTO steps VALUES (8, 15, 'broken')", [])
            .unwrap();
        let invalid_time = enc_len(1, &timestamp_message(1_800_000_000, 1_000_000_000));
        conn.execute("INSERT INTO steps VALUES (9, 15, ?1)", [invalid_time])
            .unwrap();

        let scanned = super::parse_database(&path).unwrap();
        let times: Vec<_> = scanned.messages.iter().map(|m| m.timestamp).collect();
        assert_eq!(
            times,
            [1_800_000_000_123, 1_800_100_000_123, 1_800_200_000_123]
        );
        let turns: Vec<_> = scanned.messages.iter().map(|m| m.is_turn_start).collect();
        assert_eq!(turns, [false, true, true]);
        assert_eq!(scanned.rejections.total(), 3);
        assert!(scanned
            .rejections
            .entries()
            .any(|issue| issue.key == "missing-timestamp"));
    }

    #[test]
    fn invalid_generation_timestamp_falls_back_to_session_time() {
        let mut seen = HashSet::new();
        let message = parse_gen_metadata(
            &gen_metadata_with_timestamp(b"bad-nanos", Some((1_781_000_000, 1_000_000_000))),
            "session",
            222_000,
            &mut seen,
        )
        .unwrap();

        assert_eq!(message.timestamp, 222_000);

        let mut overflow = Vec::new();
        overflow.extend(enc_varint(1, i64::MAX as u64));
        overflow.extend(enc_varint(2, 0));
        assert_eq!(proto_timestamp_ms(&overflow), None);
    }

    #[test]
    fn overlarge_varint_token_counts_fail_explicitly() {
        let mut usage = Vec::new();
        usage.extend(enc_varint(1, u64::MAX));
        usage.extend(enc_varint(2, 10));
        usage.extend(enc_varint(9, u64::MAX));
        usage.extend(enc_len(11, b"resp-overflow"));

        let mut chat_model = Vec::new();
        chat_model.extend(enc_len(4, &usage));
        chat_model.extend(enc_len(19, b"gemini-3-flash-a"));
        chat_model.extend(enc_len(21, b"Gemini 3.5 Flash (Medium)"));
        let blob = enc_len(1, &chat_model);

        let mut seen = HashSet::new();
        let error =
            super::parse_gen_metadata(&blob, "session", |_| Some(1_000), &mut seen).unwrap_err();
        assert_eq!(error.operation(), "decode Antigravity usage protobuf");
    }

    #[test]
    fn overflowing_bucket_total_fails_explicitly() {
        let mut usage = Vec::new();
        usage.extend(enc_varint(2, i64::MAX as u64));
        usage.extend(enc_varint(9, 1));
        usage.extend(enc_len(11, b"resp-total-overflow"));

        let mut chat_model = Vec::new();
        chat_model.extend(enc_len(4, &usage));
        chat_model.extend(enc_len(21, b"Gemini 3.5 Flash (Medium)"));
        let blob = enc_len(1, &chat_model);

        let mut seen = HashSet::new();
        let error =
            super::parse_gen_metadata(&blob, "session", |_| Some(1_000), &mut seen).unwrap_err();
        assert_eq!(error.operation(), "decode Antigravity usage protobuf");
        assert!(error.to_string().contains("total exceeds i64::MAX"));
    }

    #[test]
    fn duplicate_response_id_is_discarded_before_token_conversion() {
        let mut seen = HashSet::new();
        assert!(
            parse_gen_metadata(&gen_metadata(b"resp-overflow"), "session", 1_000, &mut seen,)
                .is_some()
        );

        let mut usage = Vec::new();
        usage.extend(enc_varint(2, u64::MAX));
        usage.extend(enc_len(11, b"resp-overflow"));
        let mut chat_model = Vec::new();
        chat_model.extend(enc_len(4, &usage));
        chat_model.extend(enc_len(21, b"Gemini 3.5 Flash (Medium)"));
        let duplicate = enc_len(1, &chat_model);

        assert!(parse_gen_metadata(&duplicate, "session", 1_000, &mut seen).is_none());
    }

    #[test]
    fn zero_usage_row_does_not_reserve_response_id() {
        let mut usage = Vec::new();
        usage.extend(enc_varint(1, 1132));
        usage.extend(enc_len(11, b"resp-retried"));
        let mut chat_model = Vec::new();
        chat_model.extend(enc_len(4, &usage));
        chat_model.extend(enc_len(21, b"Gemini 3.5 Flash (Medium)"));
        let zero_usage = enc_len(1, &chat_model);

        let mut seen = HashSet::new();
        assert!(parse_gen_metadata(&zero_usage, "session", 1_000, &mut seen).is_none());
        assert!(
            parse_gen_metadata(&gen_metadata(b"resp-retried"), "session", 1_000, &mut seen,)
                .is_some()
        );
    }

    #[test]
    fn recorded_output_total_and_cache_write_only_usage_are_counted() {
        for (fields, expected) in [
            (vec![(1, 1132)], None),
            (vec![(1, 1132), (4, 125)], Some((0, 0, 125))),
            (vec![(3, 340)], Some((340, 0, 0))),
            (vec![(3, 340), (9, 40)], Some((300, 40, 0))),
            (vec![(3, 340), (9, 40), (10, 0)], Some((300, 40, 0))),
        ] {
            let usage: Vec<_> = fields
                .into_iter()
                .flat_map(|(field, value)| enc_varint(field, value))
                .collect();
            let chat = [enc_len(4, &usage), enc_len(19, b"gemini-3.5-flash")].concat();
            let message =
                parse_gen_metadata(&enc_len(1, &chat), "session", 1000, &mut HashSet::new());
            assert_eq!(
                message.map(|message| (
                    message.tokens.output,
                    message.tokens.reasoning,
                    message.tokens.cache_write
                )),
                expected
            );
        }
    }

    #[test]
    fn reasoning_cannot_exceed_the_total_used_to_derive_output() {
        let usage = [enc_varint(3, 30), enc_varint(9, 40)].concat();
        let chat = [enc_len(4, &usage), enc_len(19, b"gemini-3.5-flash")].concat();
        let error = super::parse_gen_metadata(
            &enc_len(1, &chat),
            "session",
            |_| Some(1000),
            &mut HashSet::new(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("reasoning tokens exceed"));
    }

    #[test]
    fn canonicalizes_antigravity_display_models_with_strict_grammar() {
        let cases = [
            ("Gemini 3.1 Pro (High)", "gemini-3.1-pro"),
            ("Gemini 3.5 Flash (Medium)", "gemini-3.5-flash"),
            ("Gemini 3.5 Pro (High)", "gemini-3.5-pro"),
            ("Claude Opus 4.6 (Thinking)", "claude-opus-4.6"),
            ("Claude Sonnet 4.6 (Thinking)", "claude-sonnet-4.6"),
            ("Claude Fable 5", "claude-fable-5"),
            ("GPT-OSS 120B (Medium)", "gpt-oss-120b-medium"),
        ];

        for (display, expected) in cases {
            assert_eq!(
                canonical_antigravity_display_model(display).as_deref(),
                Some(expected)
            );
        }
    }

    #[test]
    fn rejects_unknown_antigravity_display_models() {
        for display in [
            "",
            "auto",
            "Gemini Pro C",
            "Gemini 3.5 Ultra (High)",
            "Gemini 3..5 Pro (High)",
            "Claude Fable Five",
            "Claude Opus 4.6 (Fast)",
            "GPT-OSS 120B",
        ] {
            assert_eq!(canonical_antigravity_display_model(display), None);
        }
    }

    #[test]
    fn trajectory_child_evidence_does_not_require_a_parent_database_or_a_type_name() {
        assert!(decode_trajectory_meta(&enc_len(6, b"main")).child.is_none());
        assert!(decode_trajectory_meta(&enc_len(5, b" ")).child.is_none());
        for evidence in [enc_len(5, b"parent"), enc_varint(17, 2), enc_len(8, &[])] {
            let child = decode_trajectory_meta(&evidence).child.unwrap();
            assert!(child.agent.is_none());
        }
    }

    #[test]
    fn gemini_orchestration_labels_reach_shared_mapping_with_the_raw_observation() {
        let defaults = crate::ModelMappings::default();
        let custom = crate::ModelMappings::from_toml(
            r#"
            [[rules]]
            pattern = "Orchestrator (Argon)"
            model = "custom-argon"
        "#,
        )
        .unwrap();
        for (backend, display, canonical) in [
            ("gemini-flash-worker-agy", None, "gemini-hydrogen"),
            (
                "",
                Some("Gemini 4 Hydrogen (Orchestrator)"),
                "gemini-hydrogen",
            ),
            (
                "",
                Some("Gemini Hydrogen (Orchestrator)"),
                "gemini-hydrogen",
            ),
            ("gemini-pro-orchestrator-neon", None, "gemini-neon"),
            ("", Some("Orchestrator (Neon)"), "gemini-neon"),
            ("MODEL_PLACEHOLDER_M537", None, "gemini-neon"),
            (
                "gemini-pro-orchestrator-g1-pro",
                Some("Orchestrator (Argon)"),
                "gemini-argon",
            ),
            ("MODEL_PLACEHOLDER_M667", None, "gemini-carbon"),
        ] {
            let record = parse_gen_metadata(
                &gen_metadata_with_model(
                    b"id",
                    None,
                    backend.as_bytes(),
                    display.map(str::as_bytes),
                ),
                "s",
                1000,
                &mut HashSet::new(),
            )
            .unwrap();
            assert_eq!(record.raw_model_id.as_ref(), display.unwrap_or(backend));
            assert_eq!(
                defaults.canonicalize_observation(&record.raw_model_id, &record.model_id),
                canonical
            );
            if canonical == "gemini-argon" {
                assert_eq!(
                    custom.canonicalize_observation(&record.raw_model_id, &record.model_id),
                    "custom-argon"
                );
            }
        }
        assert_eq!(
            defaults.canonicalize("MODEL_PLACEHOLDER_M9999"),
            "model_placeholder_m9999"
        );
    }

    #[test]
    fn display_model_overrides_backend_response_model() {
        let mut seen = HashSet::new();
        let message = parse_gen_metadata(
            &gen_metadata_with_model(
                b"resp-display",
                None,
                b"gemini-pro-c",
                Some(b"Gemini 3.1 Pro (High)"),
            ),
            "session",
            1_000,
            &mut seen,
        )
        .unwrap();

        assert_eq!(message.model_id.as_ref(), "gemini-3.1-pro");
        assert_eq!(message.raw_model_id.as_ref(), "Gemini 3.1 Pro (High)");
        assert_eq!(message.dedup_key, Some(response_dedup_key("resp-display")));
    }

    #[test]
    fn usage_keeps_backend_or_raw_display_model_when_display_is_not_canonical() {
        let mut seen_without_display = HashSet::new();
        let missing_display = super::parse_gen_metadata(
            &gen_metadata_with_model(b"resp-missing", None, b"gemini-pro-c", None),
            "session",
            |_| Some(1_000),
            &mut seen_without_display,
        )
        .unwrap()
        .unwrap();
        assert_eq!(missing_display.model_id.as_ref(), "gemini-pro-c");
        assert_eq!(missing_display.provider_id.as_ref(), "google");

        let mut seen_unknown_display = HashSet::new();
        let unknown_display = super::parse_gen_metadata(
            &gen_metadata_with_model(
                b"resp-unknown",
                None,
                b"gemini-pro-c",
                Some(b"Gemini Pro C"),
            ),
            "session",
            |_| Some(1_000),
            &mut seen_unknown_display,
        )
        .unwrap()
        .unwrap();
        assert_eq!(unknown_display.model_id.as_ref(), "Gemini Pro C");
        assert_eq!(unknown_display.provider_id.as_ref(), "google");

        let mut seen_private_display = HashSet::new();
        let private_display = super::parse_gen_metadata(
            &gen_metadata_with_model(
                b"resp-private",
                None,
                b"backend-route-v7",
                Some(b"Internal Preview"),
            ),
            "session",
            |_| Some(1_000),
            &mut seen_private_display,
        )
        .unwrap()
        .unwrap();
        assert_eq!(private_display.model_id.as_ref(), "Internal Preview");
        assert_eq!(private_display.provider_id.as_ref(), "unknown");
    }

    #[test]
    fn dedupes_repeated_response_ids() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dupes.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE gen_metadata (idx integer, data blob, size integer);
             CREATE TABLE trajectory_metadata_blob (id text, data blob);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
            params![trajectory_meta()],
        )
        .unwrap();
        for idx in 0..2 {
            conn.execute(
                "INSERT INTO gen_metadata (idx, data, size) VALUES (?1, ?2, 0)",
                params![idx, gen_metadata(b"resp-1")],
            )
            .unwrap();
        }
        drop(conn);

        let messages = parse_database(&path);

        assert_eq!(messages.len(), 1);
    }

    #[test]
    fn backend_only_model_row_is_kept_with_surrounding_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mixed.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE gen_metadata (idx integer, data blob, size integer);
             CREATE TABLE trajectory_metadata_blob (id text, data blob);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
            params![trajectory_meta()],
        )
        .unwrap();
        for (idx, blob) in [
            gen_metadata(b"good-1"),
            gen_metadata_with_model(b"bad", None, b"gemini-pro-c", None),
            gen_metadata(b"good-2"),
        ]
        .into_iter()
        .enumerate()
        {
            conn.execute(
                "INSERT INTO gen_metadata (idx, data, size) VALUES (?1, ?2, 0)",
                params![i64::try_from(idx).unwrap(), blob],
            )
            .unwrap();
        }
        drop(conn);

        let scanned = super::parse_database(&path).unwrap();

        assert_eq!(scanned.messages.len(), 3);
        assert_eq!(scanned.messages[1].model_id.as_ref(), "gemini-pro-c");
        assert_eq!(scanned.messages[1].provider_id.as_ref(), "google");
        assert!(scanned.rejections.is_empty());
        assert!(scanned.interrupted.is_none());
    }

    #[test]
    fn missing_database_remains_a_input_error() {
        let dir = tempfile::tempdir().unwrap();
        let error = super::parse_database(&dir.path().join("missing.db")).unwrap_err();

        assert_eq!(error.operation(), "open SQLite input read-only");
    }

    #[test]
    fn file_uri_to_path_handles_windows_posix_and_unc() {
        assert_eq!(
            file_uri_to_path("file:///C:/Users/Frank/obsidian-vault").as_deref(),
            Some("C:/Users/Frank/obsidian-vault")
        );
        assert_eq!(
            file_uri_to_path("file:///home/frank/project").as_deref(),
            Some("/home/frank/project")
        );
        assert_eq!(
            file_uri_to_path("file://server/share/code").as_deref(),
            Some("//server/share/code")
        );
        assert_eq!(
            file_uri_to_path("file:///D:/My%20Project").as_deref(),
            Some("D:/My Project")
        );
    }
}
