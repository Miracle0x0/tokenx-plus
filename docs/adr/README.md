# Architecture decision records

Architecture decision records (ADRs) document accepted Tokenx contracts and the reasons behind them. The numbered files are authoritative when a summary elsewhere conflicts with a decision.

| ADR | Decision | Status |
| --- | --- | --- |
| [0001](0001-no-silent-fallback.md) | No silent fallback and local input integrity | Accepted |
| [0002](0002-client-identity-catalog.md) | Client identity catalog and local input authority | Accepted |
| [0003](0003-single-copy-memory-pipeline.md) | Prepared input, single-copy fold, and cache storage | Accepted |
| [0004](0004-period-views-derive-from-daily.md) | Usage aggregation, identity, and pricing contract | Accepted |
| [0005](0005-explicit-subscription-usage-boundary.md) | Subscription Usage and credential boundary | Accepted |
| [0006](0006-deterministic-cli-command-semantics.md) | Deterministic CLI command semantics | Accepted |
| [0007](0007-tui-client-universe-and-view-selection.md) | TUI generation, projection, and presentation contract | Accepted |
| [0008](0008-semantic-tui-theme-contract.md) | Semantic TUI theme contract | Accepted |
| [0009](0009-canonical-generation-architecture.md) | Canonical generation architecture | Accepted |
| [0010](0010-tokenx-clean-target.md) | Tokenx clean target | Accepted |
| [0011](0011-frame-owned-tui-protocol.md) | Frame-owned TUI protocol | Accepted |
| [0012](0012-configurable-pricing-source-order.md) | Configurable public pricing-source order | Accepted |
| [0013](0013-configurable-model-mappings.md) | Configurable model mappings | Accepted |
| [0014](0014-observed-service-tier-pricing.md) | Observed service-tier pricing | Accepted |
| [0015](0015-display-before-background-persistence.md) | Display before background persistence | Accepted |
| [0016](0016-buffered-and-compressed-cache-io.md) | Buffered and compressed cache I/O | Accepted |
| [0017](0017-claude-code-cache-duration-pricing.md) | Claude Code cache-duration pricing | Accepted |
| [0018](0018-claude-input-reconciliation.md) | Claude input reconciliation before pricing | Accepted |
| [0019](0019-claude-cost-state-usage.md) | Claude cost-state usage reconciliation | Accepted |
| [0020](0020-omp-message-and-session-identity.md) | OMP message deduplication and child-session identity | Accepted |
| [0021](0021-opencode-sqlite-schemas-and-discovery.md) | OpenCode SQLite schemas, discovery, and accounting | Accepted |
| [0022](0022-github-release-artifacts.md) | Version-triggered native GitHub Release assets | Accepted |
| [0023](0023-claude-recorded-usage-and-catalog-identity.md) | Claude recorded usage and catalog identity | Accepted |
| [0024](0024-copilot-cross-file-snapshots.md) | Copilot cross-file usage snapshots | Accepted |
| [0025](0025-codex-response-usage-settlement.md) | Codex response usage settlement | Accepted |
| [0026](0026-claude-verified-append-parsing.md) | Claude verified append parsing | Accepted |
| [0027](0027-billing-provider-custom-pricing.md) | Billing-provider custom pricing | Accepted |
| [0028](0028-request-usage-and-pricing.md) | Disjoint usage buckets and request-level pricing | Accepted |
| [0029](0029-machine-attribution.md) | Machine attribution as a generation projection | Accepted |
| [0030](0030-price-provenance.md) | Captured catalog price provenance | Accepted |
| [0031](0031-claude-advisor-usage.md) | Claude advisor usage reconciliation | Accepted |
| [0032](0032-roocode-current-task-usage.md) | Roo Code current task usage | Accepted |
| [0033](0033-dsh-streaming-transcripts.md) | DSH streaming transcripts | Accepted |
| [0034](0034-selected-row-request-pricing.md) | Selected-row request pricing | Accepted |
| [0035](0035-hermes-recorded-call-times.md) | Hermes recorded call times | Accepted |
| [0036](0036-explicit-offline-mode.md) | Explicit offline mode | Accepted |
| [0037](0037-decoder-production-source-contract.md) | Production source ownership for decoder contracts | Accepted |
| [0038](0038-opencode-claude-session-ownership.md) | OpenCode ownership of native Claude sessions | Accepted |
| [0039](0039-jiff-calendar-and-time-parsing.md) | Jiff calendar and timestamp semantics | Accepted |
| [0040](0040-litellm-gpt-provider-scope.md) | LiteLLM GPT provider scope | Accepted |
| [0041](0041-antigravity-local-history.md) | Antigravity local history and transcript accounting | Accepted |
| [0042](0042-verified-models-cache-reuse.md) | Verified generation reuse for Models | Accepted |
| [0043](0043-gemini-price-keys.md) | Gemini model names and price keys | Accepted |
| [0044](0044-kunavo-request-pricing.md) | Kunavo request pricing from models.dev | Accepted |
| [0045](0045-haiku-snapshot-cost.md) | Claude Code recorded cost for Haiku aggregates | Accepted |
| [0046](0046-litellm-catalog-aliases.md) | Direct LiteLLM catalog aliases | Accepted |

## Conventions

New ADRs use the next sequential four-digit number and contain `Status`, `Context`, and `Decision` sections. Update an accepted ADR when its established contract changes; create a new ADR when a later decision supersedes or materially reframes it.
