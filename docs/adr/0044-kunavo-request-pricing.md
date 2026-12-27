# ADR 0044 — Kunavo request pricing from models.dev

## Status

Accepted. Extends ADR 0014 and ADR 0028.

## Context

The models.dev reader discarded Kunavo's 272,000-token context rates. A
cached base price could therefore yield a complete but understated estimate
even when a request crossed the published threshold.

## Decision

Read the 272,000-token context tier for the exact models.dev keys under
`kunavo/` identified in [Tokscale's pricing fix](https://github.com/junhoyeo/tokscale/commit/27e288571b2d86b8e2a94bc7ab018362d846f505).

| Family | Model keys |
| --- | --- |
| GPT-5 | `gpt-5-5`, `gpt-5-6-sol`, `gpt-5-6-terra` |
| GPT-6 | `gpt-6-astra`, `gpt-6-sol`, `gpt-6-luna`, `gpt-6-1-sol`, `gpt-6-1-terra`, `gpt-6-2-astra`, `gpt-6-2-sol` |

When ordinary input plus cache reads and writes exceeds 272,000 tokens,
use the published input, output, cache-read and cache-write rates for the
entire request. Each rate comes directly from the selected row. A missing or
duplicate tier, a missing rate for a used bucket, or an aggregate above the
threshold leaves the tokens visible with a pricing diagnostic and no cost.

Advance the shared pricing cache to schema 6 and renew the catalog fingerprint.
The previous schema lost the tier during decoding. Online acquisition refreshes
old catalogs and offline acquisition reports their unavailability until refreshed.
Input shards remain independent of pricing.
