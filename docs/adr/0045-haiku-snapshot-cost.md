# ADR 0045 — Claude Code recorded cost for Haiku aggregates

## Status

Accepted. Refines ADR 0003, 0004, 0019, 0030, 0034 and 0042.

## Context

Claude Code can record Haiku 5.5 background calls only in cumulative
`cost-state.modelUsage`. A session above 100,000 prompt tokens may contain
short requests, long requests or both. Its per-model amount includes calls
also present in the transcript, so adding it to their prices counts them twice.

## Decision

Use the recorded Haiku 5.5 amount only when a public row requires per-request
tier selection and the remaining aggregate exceeds 100,000 prompt tokens.
Ordinary estimates, explicit custom pricing and other models retain their
existing rules. The amount must be finite and nonnegative. A nonzero or invalid
`webSearchRequests` counter prevents attributing the amount to tokens alone.

Match by native session and source model before user mappings. A mirror must
cover all merged counters to supply the amount. Equal copies must agree.
Subtract each deduplicated detail's tokens and complete price once, including
detail outside the requested dates. Preserve the original date of each detail
and assign the remainder to the session start. Ambiguous splits across model
keys, incomplete prices, conflicting amounts or a negative remainder leave the
existing `requestTierUnavailable` diagnostic in place.

Report `ClaudeCostState` with the raw model key in `costProvenance`. The
amount covers the residual tokens without establishing individual request
prices. Repricing detail can change how the amount is distributed across days.
Input shard format 12 retains the observed amount before reconciliation.
Generation schema 24 invalidates previously unpriced results.
