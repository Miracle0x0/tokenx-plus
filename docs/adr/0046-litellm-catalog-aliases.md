# ADR 0046: Direct LiteLLM catalog aliases

## Status

Accepted. Extends ADR 0012, ADR 0030 and ADR 0043.

## Context

LiteLLM can publish a price key such as `gemini/gemini-4-helium` with only
an `alias_of` reference to `gemini/gemini-helium`. Decoding only the rate
fields discarded the reference, so exact lookup missed the price.

## Decision

Resolve a single reference during LiteLLM download. The target must have
usable prices in the original catalog. Both keys must share their outer
route prefix or both be unprefixed. Explicit provider declarations must
agree. Any explicit rate on the alias, including zero, preserves its own
card in full. No rates are combined across rows.

Store the resulting card under the alias key. Exact lookup, source order,
model grouping and the matched key in price provenance stay unchanged.
Chains and cycles cannot create prices.

Pricing cache schema 7 and the new catalog fingerprint retire snapshots
that lost the references. Online acquisition refreshes old catalogs.
Offline acquisition reports them as unavailable until refreshed.
