# Pricing semantics

Tokenx estimates token costs using configured prices. It identifies the
recorded Claude Code amounts used for eligible Haiku 5.5 aggregates separately.

## Local usage cost

For local usage, parsers emit token usage. App or vendor fields such as
`cost`, `credits`, `cost_usd`, `dollar_float`, `spendCents`,
`estimated_cost_usd`, `actual_cost_usd`, and `usage.cost.total` are ignored.

`AttributedUsageRecord.cost` is derived by applying Tokenx pricing to these token
buckets:

- input tokens
- output tokens
- cache read tokens
- cache write or cache creation tokens
- reasoning tokens

Codex includes cache reads and writes in `input_tokens`. Tokenx subtracts
`cached_input_tokens` (or `cache_read_input_tokens`) and
`cache_write_input_tokens` from that inclusive input count, then prices the three
buckets separately. Cache writes use the catalog's
`cache_creation_input_token_cost`, including custom overrides. An absent
`cache_write_input_tokens` means zero; no write volume is inferred. For native
OpenAI GPT-5 models before GPT-5.6, missing cache-write rates use the selected
row's matching input tariff, including request and service tiers. Explicit write
rates remain authoritative; reseller routes and custom overrides are excluded. See [Codex token usage](facts/codex.md).

Rows without positive token buckets are not usage rows. Cost-only or
credits-only records are dropped instead of being converted into local token
cost.

Total-only usage records with accepted client attribution use the fixed bucket
allocation from [ADR 0004](adr/0004-period-views-derive-from-daily.md). Their
derived cost is approximate because the recorded total is projected into buckets
before pricing.

See [ADR 0004](adr/0004-period-views-derive-from-daily.md).

## Catalog refresh and offline use

Reports normally refresh stale or missing public catalogs. `--offline` binds
only local catalogs and custom overrides, retaining explicit diagnostics for
unavailable pricing. The TUI also skips background pricing refresh in this mode.
Use `tokenx pricing refresh --no-spinner` to force refresh all public catalogs.
Each source replaces its cache atomically; failed sources retain their old file,
and refresh diagnostics produce a nonzero command status.

OpenRouter lists variable-price routes such as `openrouter/auto` with both
`prompt` and `completion` set to `"-1"`. Tokenx omits these entries from
the fixed-rate catalog. Explicit zero rates remain valid, and malformed
prices still produce refresh diagnostics. [OpenRouter Auto Router pricing](https://openrouter.ai/openrouter/auto)

## Pricing Source authority

Exact custom overrides from `custom-pricing.json` are checked first: a matching
billing-provider scope precedes the global model row. For a
canonical `deepseek-v4` family model, an exact OpenRouter row carrying
time-period prices is checked before the general public-catalog order. Otherwise,
Tokenx searches public catalogs in the configured order, whose default is
LiteLLM, OpenRouter, and models.dev. A forced
`--pricing-source` limits lookup to one catalog. Public lookup matches the
model's [price key](#model-identity-before-pricing) against the exact model
component of each catalog row. Catalog components normalize unsuffixed
Claude numeric versions (`claude-opus-5-5` and `claude-opus-5.5`); dated,
fast/batch, private, and route-specific variants remain distinct. Lookup results
retain the raw catalog key.

LiteLLM rows without rates may declare `alias_of`. Tokenx copies the full
rate card from a directly priced target in the same provider namespace.
Explicit prices, including zero, take precedence. Missing targets, indirect
aliases, cycles and conflicting providers supply no rates. The selected
alias key remains visible in `costProvenance`.

The public-catalog order can be changed with `pricingSourceOrder` in
`settings.json`, or from the TUI pricing-source order panel (`o`). The setting
must contain all three public catalogs exactly once. Changing it invalidates the
Generation pricing identity. Valid input-record shards for unchanged inputs are
reused and their records are re-priced and re-aggregated; raw transcript parsing
is not repeated for those cache hits. The DeepSeek V4
OpenRouter time-period rule remains ahead of this configurable order.

A non-empty observed provider, or otherwise shared deterministic model-family
inference, defines provider scope. Exact rows for a known provider are selected
before exact unscoped rows across all catalogs; catalog order breaks ties inside
each class. LiteLLM's unprefixed `claude-*` and `gpt-*` rows belong to
Anthropic and OpenAI respectively when `litellm_provider` declares that
provider. Within LiteLLM a usable native row takes precedence over routes for
the same provider. A prefixed LiteLLM GPT row belongs to its outer provider,
so usage recorded with provider `gmi/openai` selects the GMI tariff in
`gmi/openai/gpt-6-astra`. With unknown
provider scope, only an exact unscoped row is eligible.
Prefix, substring, fuzzy/edit-distance, arbitrary separator, and private alias
matching are not pricing strategies.

### Codex service-tier pricing

Codex `event_msg/thread_settings_applied` snapshots supply
`payload.thread_settings.service_tier`. The setting applies to subsequent usage
records and survives cached and incremental parsing. A later setting does not
reprice earlier records; inherited fork settings do not configure the child.
Missing or null tier metadata uses the model's ordinary catalog estimate.
`default` uses ordinary rates, `fast` and `priority` select the catalog's
`_priority` rates, and `flex` selects `_flex` rates. Model identity and grouping
remain independent of tier.

LiteLLM's per-token input, output, cache-read, and cache-creation tier fields are
retained, including `_above_272k_tokens_priority` and
`_above_272k_tokens_flex`. When long-context pricing is present, tier selection
uses inclusive prompt size (ordinary input plus cache reads and writes). Above
272,000 prompt tokens, the long-context rates apply to the whole request, including ordinary/default pricing. Output volume alone cannot select a long-context tier.
No fixed multiplier is inferred. Custom rows can provide the same per-token
suffix fields; for example, `input_cost_per_token_priority`. Custom overrides
and configured catalog order keep their existing authority: rates are not
assembled from different sources.

An unsupported explicit tier or a missing/invalid rate for a used token bucket
leaves that record's tokens intact but excludes its cost. The generation reports
`serviceTierUnavailable` with the model, tier, and affected record count, and
pricing status becomes `availableWithWarnings` when catalogs are otherwise
available. These usage-derived diagnostics survive generation-cache reuse.

The recorded setting is evidence of requested service, not a server-confirmed
billing tier. [OpenAI Fast mode](https://developers.openai.com/api/docs/guides/fast-mode)
can serve a request at the standard tier; the inspected Codex token events do
not record that response tier. Local costs remain catalog estimates, separate
from invoices and [ChatGPT credit consumption](https://learn.chatgpt.com/docs/agent-configuration/speed).

### Request-level tiers and aggregate usage

For xAI rows with explicit 200k rates, ordinary input plus cache reads selects the whole-request rate at 200,000 prompt tokens. OpenAI 272k rates and [eligible Kunavo models.dev rates](adr/0044-kunavo-request-pricing.md) use ordinary input plus both cache buckets and apply to the full request strictly above 272,000 tokens. All rates come from the selected row. Missing required rates exclude cost with a diagnostic.

For the native Google LiteLLM rows for `gemini-3.1-pro-preview` and
`gemini-3.1-pro-preview-customtools`, ordinary input plus cache reads **above**
200,000 tokens selects the higher card for the entire request, including
output, reasoning and cache reads. A headless Gemini model summary establishes
a single request only with `api.totalRequests` equal to one. Ambiguous
above-threshold totals retain tokens and report `requestTierUnavailable`.
Custom, reseller, Vertex and mixed-tier cards keep their own pricing rules.

Grok completion records retain `modelCalls`. Only an explicit count of one establishes a single request; multiple calls, missing counts, and cumulative-only usage are aggregates. When such an aggregate reaches a request-tier boundary, its constituents cannot be priced from their sum or arithmetic mean. Tokens remain reportable, cost is excluded, and `requestTierUnavailable` identifies the uncertainty. Below the boundary, the aggregate cannot contain a request that crosses it and uses the ordinary rates. See [request usage and pricing](adr/0028-request-usage-and-pricing.md).

### Haiku 5.5 prompt-length pricing

For Haiku 5.5, ordinary input plus cache reads and writes determines prompt size.
Strictly above 100,000 tokens, the selected row's `_above_100k_tokens` rates apply
to the entire request, including output and each cache-write duration. A missing
used-bucket rate excludes cost with a diagnostic. Aggregated usage above the
boundary cannot establish the price of each request. A custom row without an
explicit 100k card retains its flat price.

When a public catalog cannot price a Claude Code aggregate for this reason,
Tokenx uses the model's recorded `costUSD` minus the cost of deduplicated
assistant and advisor records already counted for that session and model.
The remaining amount follows the snapshot's session start time. The calculation
includes matching detail outside the selected dates. Missing or conflicting
amounts, incomplete detail prices and negative remainders leave the aggregate
unpriced with `requestTierUnavailable`. See [Haiku snapshot accounting](adr/0045-haiku-snapshot-cost.md).

### Claude Code cache durations

Claude accounting uses recorded assistant, advisor, and cumulative snapshot usage.
Tool-output text and request replay records add no separate tokens. See
[Claude Code fields and accounting](facts/claude-code.md).

Claude Code records one-hour cache creation in
`usage.cache_creation.ephemeral_1h_input_tokens`. Tokenx retains it as a subset
of `cache_creation_input_tokens`: ordinary cache writes are the total minus
the one-hour portion, and token totals count the combined write volume once.
An absent split means zero observed one-hour writes. Duplicate streaming
records merge each raw counter by maximum before bounding the one-hour subset
by the final cache-write total.

Ordinary writes use `cache_creation_input_token_cost`; one-hour writes use
`cache_creation_input_token_cost_above_1hr`, including the optional
`cache_creation_input_token_cost_above_1hr_above_200k_tokens` tier. The existing
per-bucket tier calculation applies separately to each duration. Rates come
from the selected catalog row, with no inferred multiplier or supplementation
from another source. Anthropic publishes different rates for the two durations;
see [prompt-cache pricing](https://platform.claude.com/docs/en/build-with-claude/prompt-caching#pricing).

An observed one-hour write without a valid one-hour rate retains its tokens
but excludes that record's cost. The generation reports
`cacheWrite1hUnavailable` and `availableWithWarnings` when catalogs are
otherwise available. Explicit zero rates are valid. These diagnostics survive
generation-cache reuse; repricing uses the duration evidence in input
shards. See [ADR 0017](adr/0017-claude-code-cache-duration-pricing.md).

### DeepSeek V4 time-period pricing

OpenRouter time-period prices use the usage record's request timestamp in UTC.
`utc_start` and `utc_end` are `HHMM` clock values rather than minute offsets.
The start is inclusive, the end is exclusive, and a start later than the end
wraps across midnight. `utc_days` is evaluated from the UTC weekday at the
request instant; an entry with days but no clock window applies for those whole
UTC days.

All matching entries are applied in source order. Later entries replace only
the price fields they contain, while omitted price fields retain the base rate
or an earlier matching value. A missing timestamp or no matching time entry uses
the model's base price. Time-period selection is currently limited to the
`deepseek-v4` family; token accounting and all non-DeepSeek V4 pricing behavior
remain unchanged.

### Model identity before pricing

Tokenx resolves model identity before aggregation and pricing. The optional
[`model-mappings.toml`](configuration.md#model-mappings) supplies ordered exact
or `*` wildcard rules ahead of the bundled aliases. A missing file enables the
bundled defaults, while an invalid file is a configuration error. Parsers and
input shards retain raw observations. Both usage and `pricing lookup`
apply the configured rules once. All names merged into a model share one price
key, which normally equals the final mapped name.

Four Gemini models keep their original price keys for public catalogs and
custom overrides. For example, both `Gemini 4 Neon (High)` and `Gemini Neon`
appear as `gemini-neon` and use the `gemini-4-neon` rate. The reported
`matchedKey` retains the selected row's full key, including any provider prefix.

| Report model ID | Price key |
| --- | --- |
| `gemini-neon` | `gemini-4-neon` |
| `gemini-hydrogen` | `gemini-4-hydrogen` |
| `gemini-argon` | `gemini-4-argon` |
| `gemini-carbon` | `gemini-4-carbon` |

If no pricing match exists, derived cost stays `$0.00`. The unresolved model id
should remain visible so the missing catalog entry can be fixed explicitly.

See [ADR 0004](adr/0004-period-views-derive-from-daily.md) and
[ADR 0043](adr/0043-gemini-price-keys.md).

## Custom pricing overrides

Create `custom-pricing.json` in the Tokenx config directory:

```json
{
  "models": {
    "kimi-k2.6": {
      "input_cost_per_million_tokens": 2.0,
      "output_cost_per_million_tokens": 8.0,
      "cache_read_input_token_cost_per_million_tokens": 0.3,
      "pricingSource": "https://docs.fireworks.ai/serverless/pricing",
      "notes": "Kimi K2.6 local usage override"
    }
  },
  "provider_overrides": [
    {
      "provider_id": "gateway-a",
      "model_id": "gpt-5",
      "pricing": {
        "input_cost_per_million_tokens": 1.0,
        "output_cost_per_million_tokens": 4.0,
        "cache_read_input_token_cost_per_million_tokens": 0.1
      }
    }
  ]
}
```

Supply at least one base input or output price, per token or per million
tokens. Each rate accepts one unit only. Rates must be finite and nonnegative.
An explicit zero means free.
Cache-read and cache-creation prices are optional. Scoped rows must provide a
rate for every used bucket.
One-hour cache creation accepts
`cache_creation_input_token_cost_per_million_tokens_above_1hr` and
`cache_creation_input_token_cost_per_million_tokens_above_1hr_above_200k_tokens`,
or the corresponding per-token fields without `_per_million_tokens`.
Haiku 5.5 also accepts `_above_100k_tokens` variants for input, output, cache
read, ordinary cache write, and one-hour cache write, in both units.
For 272k pricing, global and provider-scoped rows accept
`cache_creation_input_token_cost_above_272k_tokens` or
`cache_creation_input_token_cost_per_million_tokens_above_272k_tokens`.
The selected write rate applies to all ordinary cache writes in a request
with more than 272,000 prompt tokens.

Overrides are exact-only and case-insensitive:

- Use the model's [price key](#model-identity-before-pricing) for both
  `models` and `provider_overrides`.
- `tokenx pricing lookup <model>` uses the same key as local usage.

Billing labels are matched as complete strings after trimming whitespace and
lowercasing ASCII. `gateway-a` and `gateway_a` remain distinct, as do
`openrouter/google` and `google`. Missing, blank, or `unknown` labels cannot
select scoped prices. A scoped row wins as a whole: missing rates for used
buckets exclude that record's cost and produce `billingRateUnavailable`, while
its tokens remain visible. Duplicate provider/model scopes disable every
conflicting entry and emit a diagnostic. Unknown price fields, null scoped
rates, and mixed unit forms are rejected with diagnostics.

Billing evidence is separate from grouping attribution. Supported observations
are Claude record/message provider fields; Codex `model_provider`; Pi and OMP
message providers; OpenCode and Kilo provider IDs; Hermes `billing_provider`;
Goose provider names; Cline `modelInfo.provider`; Roo `modelInfo.providerId`;
Droid provider locks; Junie usage providers; OpenClaw recorded model/provider
snapshots; DSH request/usage provider fields; and
Zed's verified `zed.dev` ownership. Model-derived providers, protocol-only
labels, Copilot OTEL provider/system attributes, and model-only cumulative
snapshots do not establish a channel.
Conflicting Claude copies remain unscoped. These labels distinguish recorded
channels, not accounts or verified invoices.

Restart the command after editing the file because overrides are loaded at
startup.

## JSON price provenance

Models JSON includes `costProvenance` on each model and on `data.totals`. TUI exports carry it on models, totals, agents, and daily rows. The value records the sources captured when costs were calculated:

```json
{
  "complete": true,
  "sources": [
    {
      "source": "Custom",
      "matchedKey": "gpt-5",
      "billingProvider": "gateway-a",
      "serviceTier": null
    }
  ]
}
```

`source` names the selected catalog, custom configuration, or `ClaudeCostState`. `matchedKey` identifies the price row or the original Claude `modelUsage` key. `billingProvider` identifies a matched custom billing scope. `serviceTier` retains the observed tier or null. Aggregates contain the sorted union of participating sources, including mixed catalogs and explicit zero prices.

`complete` means every participating token-bearing record had rates for its used buckets or a reconciled Claude snapshot amount. Unmatched models, unavailable pricing, incomplete selected rates, and excluded pricing errors make it false. Explicit zero rates remain complete. A zero cost alone cannot establish free usage. An empty aggregate has no sources and is complete. Source availability and local input health remain separate diagnostics.

Origins and completeness are retained in the generation and follow client filtering and regrouping. Source-record shards stay free of derived prices and provenance, so changed pricing is applied again to the same token evidence. See [ADR 0030](adr/0030-price-provenance.md).

## Cache files

Pricing data is cached under `${TOKENX_CONFIG_DIR}/cache/`:

- `pricing-litellm.json`
- `pricing-openrouter.json`
- `pricing-models-dev.json`

Pricing cache schema 7 retains resolved LiteLLM aliases, declared native
provider identity and request-tier prices in the `version` and `data` envelope.
File modification time determines the one-hour freshness window. Older
formats are refreshed.
Identical fetched data renews only the file timestamp; changed data replaces
the cache atomically. Deleting these files forces a fetch on the next online lookup
or usage load that needs pricing; offline runs report missing catalogs.

Input-record shards retain token buckets, timestamps, model/provider identity,
separate billing evidence, observed service tier, cache durations and eligible
Haiku snapshot amounts. Derived prices and reconciled amounts live only in
the Generation cache, which is invalidated when the pricing context changes.

In online mode, headless usage commands refresh missing or expired public catalogs before
building their generation. The TUI enters immediately from its captured local
snapshot and performs the same refresh in its supervised background acquisition
lifecycle, reusing already loaded fresh catalogs while their file identities,
sizes, and modification times match. If refreshed catalog identity changes, the TUI installs a newly
priced generation when the background build completes; the existing generation
remains visible during a warm refresh.

All three catalog downloads share the same three attempts per source for
connection failures, retryable HTTP statuses and interrupted response bodies.
A complete but malformed JSON document fails immediately. Each retry remains
visible in diagnostics. When a projected model lacks complete pricing, the
table and TUI warnings can name one affected model. JSON retains the per-row
`costProvenance` fields.

If refresh fails, readable older catalogs remain usable and pricing status
becomes `cachedFallback`. A partial catalog set or custom-only pricing remains
usable with `availableWithWarnings`; it is never reported as complete public
pricing. Successfully fetched data remains active for the current acquisition
when cache persistence fails; the write failure is reported as a warning
instead of replacing fresh rates with missing or stale disk state.

## Standalone lookup

```bash
tokenx pricing lookup claude-sonnet-4-5 --no-spinner
tokenx pricing lookup grok-code --pricing-source openrouter --no-spinner
tokenx pricing lookup gpt-5 --pricing-source custom --billing-provider gateway-a --no-spinner
tokenx pricing overrides --json
```

Custom-only lookup and override listing never access the network. Other lookups
use cached catalogs when `--offline` is set. JSON lookup and listing
identify a matched scope with `billingProvider`; an omitted custom scope is
global. Missing lookup rates are null; explicit zero rates remain zero.

Standalone lookup applies the same model mappings and syntax cleanup as local
usage before matching an exact price key. When the matched row carries
time-period pricing, text output lists the UTC schedule
and JSON output includes `pricing.timePeriodPrices`.
One-hour cache-write rates appear in text output and JSON's
`pricing.cacheCreationInputTokenCostAbove1hr`, with the optional long-context
rate in `pricing.cacheCreationInputTokenCostAbove1hrAbove200kTokens`.

## Subscription usage is separate

The TUI Subscription tab calls provider-specific quota endpoints and shows what the
provider reports. Those numbers are not mixed into normal local token reports.
