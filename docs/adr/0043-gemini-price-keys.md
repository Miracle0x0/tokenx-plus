# ADR 0043: Gemini model names and price keys

## Status

Accepted. Refines ADR 0004, ADR 0013, ADR 0027, and ADR 0041.

## Context

Gemini dropped the version number from Neon, Hydrogen, Argon, and Carbon.
Grouping old and new observations under the current names split them from
the existing public rates and custom overrides keyed by `gemini-4-*`.

## Decision

Keep the mapped model ID for display, aggregation, sessions, and provider
attribution. For exactly `gemini-neon`, `gemini-hydrogen`, `gemini-argon`, and
`gemini-carbon`, select the corresponding `gemini-4-*` price key. This applies
to automatic and forced public sources, global and billing-provider custom
prices, and standalone lookup. Other IDs keep their existing price keys.

Select one key before matching rates. A missing row stays unpriced. Source
order, provider scope, and request pricing remain unchanged. Provenance keeps
the full key of the selected row. Advance the pricing fingerprint to recompute
cached costs from the existing catalogs and cost-free input shards.
