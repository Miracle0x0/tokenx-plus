# ADR 0042 — Verified generation reuse for Models

## Status

Accepted. Refines ADR 0003, ADR 0006 and ADR 0009.

## Context

Repeated headless reports rebuilt both indexes even when the TUI or
`cache warm` had already published a matching generation. A headless report
must reflect the current input inventory immediately. The TUI can show
previously installed data while its background acquisition runs.

## Decision

`models` prepares the selected inventory once per invocation. It may project
a validated generation only when the current discovery and the saved health
are clean, the acquisition configuration matches in full, and the source
fingerprint matches. This applies regardless of the generation's age. A
discovery error can produce the same inventory as an empty directory, so the
fingerprint alone cannot establish a hit. The report binds current catalog
diagnostics and retains usage-derived diagnostics in their original order.

On a miss the engine consumes that same prepared inventory. A cache read
failure is reported on stderr. Only the TUI and `cache warm` publish
generations. The TUI's startup, refresh and retry timing are unchanged.

Public price selection can be reused within a pricing snapshot for the
same canonical model and resolved provider scope. Custom billing overrides
take precedence. Forced sources bypass automatic lookup. Each request still
selects its own time period, service tier and token thresholds.

Source eligibility, reconciliation and deduplication cover the whole input.
For dates outside the report, the fold may skip cost estimation only when
validated usage and all applicable rates guarantee finite arithmetic. If
the check is inconclusive the fold computes prices for every eligible row
to preserve pricing rejection counts. The accumulator applies the date
filter before updating any usage or session totals.

## Consequences

Repeated reports still pay for discovery, pricing snapshot creation and
generation validation. A hit avoids reading record shards and rebuilding
both indexes. A mismatch can incur a full generation decode before the fold.
Short-lived headless scans can trade extra allocator arenas for throughput.
The TUI retains its single-arena policy to limit memory retained across
refreshes.
