//! Supplement transcript usage with recorded cumulative session/model totals.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Deserialize;

use crate::input_health::{RecordRejectionReason, RejectionSummary};
use crate::model_aliases::CLAUDE_HAIKU_55_MODEL_ID;
use crate::records::{ClaudeCostSnapshot, UsageRecord};
use crate::TokenBreakdown;

#[derive(Deserialize)]
struct EntryType {
    #[serde(rename = "type")]
    entry_type: String,
}

pub(super) fn is_snapshot(line: &str) -> bool {
    serde_json::from_str::<EntryType>(line).is_ok_and(|entry| entry.entry_type == "cost-state")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CostState {
    session_id: String,
    start_time: i64,
    model_usage: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelUsage {
    input_tokens: i64,
    output_tokens: i64,
    cache_read_input_tokens: i64,
    cache_creation_input_tokens: i64,
}

pub(super) fn append_records(
    line: &str,
    messages: &mut Vec<UsageRecord>,
    rejections: &mut RejectionSummary,
) {
    let state: CostState = match serde_json::from_str(line) {
        Ok(state) => state,
        Err(_) => {
            rejections.record(RecordRejectionReason::MalformedRecord);
            return;
        }
    };
    for (model, value) in state.model_usage {
        // Invalid or missing monetary evidence must not erase valid tokens.
        let usd = value
            .get("costUSD")
            .and_then(serde_json::Value::as_f64)
            .filter(|cost| cost.is_finite() && *cost >= 0.0)
            .filter(|_| {
                value
                    .get("webSearchRequests")
                    .is_none_or(|n| n.as_u64() == Some(0))
            })
            .filter(|_| {
                crate::model_aliases::normalize_model_syntax(&model) == CLAUDE_HAIKU_55_MODEL_ID
            });
        let usage: ModelUsage = match serde_json::from_value(value) {
            Ok(usage) => usage,
            Err(_) => {
                rejections.record(RecordRejectionReason::MalformedRecord);
                continue;
            }
        };
        let mut record = UsageRecord::new(
            &model,
            crate::provider_identity::observed_provider_id("", &model),
            &state.session_id,
            state.start_time,
            TokenBreakdown {
                input: usage.input_tokens,
                // thinkingTokens is already included in outputTokens.
                output: usage.output_tokens,
                cache_read: usage.cache_read_input_tokens,
                cache_write: usage.cache_creation_input_tokens,
                ..Default::default()
            },
            0.0,
        );
        record.claude_cost_snapshot = Some(ClaudeCostSnapshot { usd });
        record.is_aggregate = true;
        record.claude_input_is_split = true;
        record.message_count = 0;
        match crate::finalization::record_finalization(&record) {
            crate::finalization::RecordFinalization::Accept => messages.push(record),
            crate::finalization::RecordFinalization::Filter => {}
            crate::finalization::RecordFinalization::Reject(reason) => rejections.record(reason),
        }
    }
}

type ModelKey = (Arc<str>, String);
type ModelTotals = BTreeMap<Arc<str>, (usize, UsageRecord)>;

fn model_key(record: &UsageRecord) -> ModelKey {
    // Reconcile source spellings (including [1m]) before user mappings, which
    // can intentionally combine otherwise distinct models for reporting.
    (
        Arc::clone(
            record
                .claude_session_id
                .as_ref()
                .unwrap_or(&record.session_id),
        ),
        crate::model_aliases::normalize_model_syntax(&record.raw_model_id),
    )
}

#[derive(Default)]
pub(super) struct CostStateReconciliation {
    totals: BTreeMap<ModelKey, ModelTotals>,
}

impl CostStateReconciliation {
    pub(super) fn push(&mut self, owner: usize, record: UsageRecord) {
        self.totals
            .entry(model_key(&record))
            .or_default()
            .entry(Arc::clone(&record.raw_model_id))
            .and_modify(|(_, existing)| {
                // Each file supplies its last snapshot. Mirrored files may
                // carry older cumulative totals; never sum these copies.
                let previous = existing.tokens.clone();
                existing.tokens.input = existing.tokens.input.max(record.tokens.input);
                existing.tokens.output = existing.tokens.output.max(record.tokens.output);
                existing.tokens.cache_read =
                    existing.tokens.cache_read.max(record.tokens.cache_read);
                existing.tokens.cache_write =
                    existing.tokens.cache_write.max(record.tokens.cache_write);
                // Only a snapshot covering the entire merged token vector can
                // supply its cost. Equal copies must agree on the amount.
                if existing.tokens == record.tokens {
                    let conflict = previous == existing.tokens
                        && existing.claude_cost_snapshot.is_some()
                        && existing.claude_cost_snapshot != record.claude_cost_snapshot;
                    existing.claude_cost_snapshot = if conflict {
                        Some(ClaudeCostSnapshot { usd: None })
                    } else {
                        record.claude_cost_snapshot
                    };
                } else if existing.tokens != previous {
                    // No single copy owns these maxima yet. A later copy may
                    // cover them exactly, unlike two conflicting full copies.
                    existing.claude_cost_snapshot = None;
                }
            })
            .or_insert((owner, record));
    }

    pub(super) fn subtract_transcript(&mut self, record: &UsageRecord) {
        if self.totals.is_empty() {
            return;
        }
        let Some(totals) = self.totals.get_mut(&model_key(record)) else {
            return;
        };
        // Detailed records keep their timestamps and cache durations. Only the
        // positive, unrepresented part of each cumulative bucket is emitted.
        let mut uncovered = record.tokens.clone();
        let target = if totals.len() == 1 {
            totals.values_mut().next()
        } else {
            totals.get_mut(&record.raw_model_id)
        };
        if let Some((_, remaining)) = target {
            subtract_buckets(&mut remaining.tokens, &mut uncovered);
            if !crate::finalization::has_positive_tokens(&uncovered) {
                if let Some(snapshot) = &mut remaining.claude_cost_snapshot {
                    snapshot.usd = snapshot
                        .usd
                        .filter(|_| {
                            record.cost_is_complete
                                && record.model_id.as_ref() == CLAUDE_HAIKU_55_MODEL_ID
                        })
                        .map(|usd| usd - record.cost)
                        .filter(|usd| *usd >= 0.0);
                }
                return;
            }
        }
        // A response that spans raw aliases has no per-alias cost split.
        for (_, remaining) in totals.values_mut() {
            remaining.claude_cost_snapshot = Some(ClaudeCostSnapshot { usd: None });
            subtract_buckets(&mut remaining.tokens, &mut uncovered);
        }
    }

    pub(super) fn validate(
        &mut self,
        mut reject: impl FnMut(usize, crate::input_health::RecordRejectionReason),
    ) {
        self.totals.retain(|_, totals| {
            totals.retain(|_, (owner, record)| {
                match crate::finalization::record_finalization(record) {
                    crate::finalization::RecordFinalization::Accept => true,
                    crate::finalization::RecordFinalization::Filter => false,
                    crate::finalization::RecordFinalization::Reject(reason) => {
                        reject(*owner, reason);
                        false
                    }
                }
            });
            !totals.is_empty()
        });
    }

    pub(super) fn into_records(self) -> impl Iterator<Item = (usize, UsageRecord)> {
        self.totals.into_values().flat_map(BTreeMap::into_values)
    }
}

fn subtract_buckets(total: &mut crate::TokenBreakdown, detail: &mut crate::TokenBreakdown) {
    for (total, detail) in [
        (&mut total.input, &mut detail.input),
        (&mut total.output, &mut detail.output),
        (&mut total.cache_read, &mut detail.cache_read),
        (&mut total.cache_write, &mut detail.cache_write),
    ] {
        let covered = (*total).min(*detail);
        *total -= covered;
        *detail -= covered;
    }
}
