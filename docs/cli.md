# CLI usage

Tokenx treats the TUI as the complete interactive local-usage product. The
CLI exposes one headless projection, `models`, plus commands whose jobs are
not TUI tabs. Command meaning is determined entirely by argv; piping or
redirecting output never selects another feature.

Run commands from a built checkout with `bun run cli --`, or use `tokenx`
with an installed repository package. For commands that support it, pass
`--no-spinner` in automation.

## Command surface

| Command | Meaning |
| --- | --- |
| `tokenx` | Exact shortcut for `tokenx tui`. |
| `tokenx tui` | Launch the complete interactive interface. |
| `tokenx models` | Print the TUI Models projection as a table or JSON. |
| `tokenx pricing ...` | Query pricing catalogs or custom overrides, or explicitly refresh public catalogs. |
| `tokenx cache ...` | Explicitly maintain Tokenx's local caches. |
| `tokenx config init-model-mappings` | Create an optional TOML model-mapping template with the default rules in comments. |

The table is the complete accepted root grammar. Every other command name is
invalid CLI usage.

## Offline operation

`--offline` is a global option and may appear before or after the subcommand:

```bash
tokenx --offline models --json --no-spinner
tokenx tui --offline
tokenx pricing lookup gpt-5.5 --offline --no-spinner
```

Offline runs use custom prices and available local pricing catalogs, including
expired catalogs, without network requests. Missing prices remain visible in
pricing diagnostics; valid token usage is still reported. Local TUI refresh,
client/group projections, and export remain available. Subscription displays
its eligible local cache and disables remote refresh.

`tokenx pricing refresh --no-spinner` explicitly refreshes every public catalog,
even when its cache is fresh. Sources publish independently and atomically;
failed sources retain their previous files. Diagnostics produce a nonzero exit
status. Combining this command with `--offline` is an invocation error.

## Interactive TUI

```bash
tokenx
tokenx tui
tokenx tui --tab models
tokenx tui --tab monthly
tokenx tui --tab sessions
tokenx tui --client opencode,claude --week
tokenx tui --theme blue --refresh 30
tokenx tui --no-refresh
tokenx tui --no-spinner
```

`--no-spinner` replaces the loading spinner and pond animation with a static
loading message.

On Overview, press `h` to switch between daily and hourly usage. Press lowercase
`l` to switch between linear and logarithmic bar heights. Tokenx saves the
scale for both views in [`overviewLogScale`](configuration.md#settings).
Linear is the default. Log scale uses `ln(1 + tokens)` to make smaller bars
visible alongside large peaks. Zero usage stays empty. In both modes, each
color spans the full bar width. Its height approximates the model family's
share of the original token count. A full row can show the two largest
shares in eighths. A partially filled row shows its largest share.
Peak and average labels show the original token counts.

In lists, scrollable views, and the Group By picker, press `j` to move down
or `k` to move up. The arrow keys work as usual. In the Clients picker,
typing `j` or `k` filters client names.

Press `o` to open the pricing-source order panel. Use the up and down arrows
to select a public catalog and `j` or `k` to move it down or up in the order.
Press `r` to restore the default order. Press Enter to save and recalculate
costs in the background.

`--tab` launches the same complete TUI and sets its initial focus. It does not
run a hidden one-tab application. Every real TUI tab is accepted:
`overview`, `subscription`, `models`, `monthly`, `weekly`, `daily`, `hourly`,
`stats`, `agents`, and `sessions`.

Requesting a tab disabled by settings is an error rather than a silent jump to
Overview. The TUI requires interactive stdin and stdout; for example,
`tokenx | jq` fails and points to `tokenx models --json`.

Monthly, Weekly, Daily, Hourly, Stats, Agents, and Sessions are intentionally
TUI-only. Their richer interactions and cross-tab state are not duplicated in
parallel CLI projection implementations.

In Models, Monthly, Weekly, Daily and Hourly, the detail footer shows the
token and cost subtotals for all rows in the selected breakdown, including
rows outside the viewport. Returning to the list restores the overall totals.

In the Hourly table, press Enter to see the selected hour broken down by
client, ordered by token usage. Use `j` and `k` to move between clients.
Esc or Backspace returns to the hour. The breakdown follows the active
client filter and closes if the selected hour disappears after a refresh.

In Sessions, Duration spans the first and last usage records in the selected
date range, including idle time. Each client row sums its session durations
and shows `-` when there are no sessions. Cache shows the percentage of input
tokens served from cache across all of the client's sessions. It divides
cache reads by the sum of uncached input, cache reads, and cache writes,
and shows `-` when there are no input tokens.

The Subscription tab is the interactive plan and quota surface. Open it
with `tokenx tui --tab subscription`.

CLI options override settings for the current TUI process and do not rewrite
`settings.json`. The TUI captures normal mouse input; use the terminal's
modified selection gesture, usually `Shift+drag`, to select terminal text.

The interface appears while local data loads in the background. Available
cached usage appears before refresh checks; an expired cache with unchanged
inputs keeps its existing statistics. New statistics appear before their cache
write completes. Refresh and cache-write failures remain visible while the
last installed data stays available.

## Models output

```bash
tokenx models --no-spinner
tokenx models --json
tokenx models --group-by client,model --no-spinner
tokenx models --group-by client,provider,model --json
tokenx models --group-by workspace,model --json
tokenx models --group-by machine,model --json --no-spinner
```

`tokenx models` and `tokenx models --group-by model` are identical. Both
derive model rows from the same usage index as the TUI Models tab, with the
same token normalization, pricing, model identity, Client and Provider
attribution, and ordering. The table exposes:

```text
Machine?/Workspace?  Model  Client  Provider  Input  Output  Cache×  Cache R  Cache W
Total  Cost  Cost/1M
```

`Machine` appears only for `machine,model`; `Workspace` appears only for `workspace,model`. `Output` is the TUI's displayed
output total, which includes reasoning tokens when the source format reports
reasoning as a component of output. JSON also preserves `output`,
`reasoning`, and `displayedOutput` separately. Each JSON model row exposes the
canonical identity as `modelId` and its presentation label as `displayName`;
grouping and pricing use `modelId`. Every model row and total includes `costProvenance`, with the actual price sources and a completeness flag; see [price provenance](pricing.md#json-price-provenance).

The supported grouping strategies exactly match the TUI Group By picker:

| Strategy | Effect |
| --- | --- |
| `model` | One row per model across Clients and Providers. |
| `client,model` | One row per Client and model pair. |
| `client,provider,model` | One row per Client, Provider, and model. |
| `workspace,model` | One row per workspace and model. |
| `machine,model` | One row per configured machine label and model; JSON rows carry `machine`. |

The comma-separated values above are the complete public set. Sessions is an
independent TUI view rather than a Models grouping dimension.

All local Models JSON uses this top-level envelope:

```json
{
  "data": {
    "groupBy": "model",
    "models": [],
    "totals": {}
  },
  "health": {
    "complete": true,
    "cleanInputs": 0,
    "degradedInputs": 0,
    "rejectedRecords": 0,
    "partialInputs": 0,
    "failedInputs": 0,
    "issues": []
  },
  "metadata": {
    "inputFootprint": {
      "codex": 0
    },
    "processingTimeMs": 0
  }
}
```

`metadata.inputFootprint` is the confirmed byte count keyed by canonical Client
ID. Its checked sum is the output's Data Size; the application does not persist a
second total.

Stdout contains only the table or JSON document. Progress, `--benchmark`
timing, Data Health summaries, warnings, and errors go to stderr. Degraded
output still exits `0` when its payload was produced; inspect `health` when
automation must react to rejected records or unavailable Inputs.

## Client and date scope

`Client` is the only public product-identity term. `--client` is repeatable or
comma-separated:

```bash
tokenx models --client opencode
tokenx models --client opencode,claude
tokenx models -c opencode -c claude
tokenx models --home /tmp/test-home --no-spinner
tokenx tui --client codex --home /tmp/test-home
```

Repeated Client ids are deduplicated. An explicit `--client` list wins,
otherwise `defaultClients` applies, and without either Tokenx uses every
accepted local Client. Unknown Clients are errors. `--home` must be an existing
directory and is authoritative for every built-in input root. Configured
`scanner.extraScanPaths` inputs remain additional roots.

The TUI resolves its Client universe once. Its Clients picker applies a
session-local projection of the installed generation without rescanning,
writing the generation cache, or resetting refresh. Manual and automatic
refresh scan the original universe. Data Health continues to describe that
complete universe.

Date boundaries are inclusive and use the one IANA calendar resolved from
`timeZone` or the operating-system timezone at command startup:

```bash
tokenx models --today
tokenx models --week
tokenx models --month
tokenx models --year 2026
tokenx models --since 2026-01-01
tokenx models --until 2026-01-31
tokenx models --since 2026-01-01 --until 2026-01-31
```

Choose one preset or a custom range. Combining presets, combining `--year`
with `--since`/`--until`, or specifying `since > until` is invalid usage.

## Subscription

```bash
tokenx tui --tab subscription
```

Subscription Usage is account-level remote quota and plan state, not locally
parsed token history. Entering the enabled Subscription tab or pressing `u` follows
the explicit provider-fetch lifecycle in ADR 0005. Local report refreshes do
not contact subscription services.

Tokenx consumes provider-owned credentials. Login, logout, account switching,
credential copying, and provider-specific synchronization are outside its
command grammar.

## Cache maintenance

```bash
tokenx cache warm
tokenx cache warm --client codex
tokenx cache prune
```

`cache warm` builds the canonical generation cache for its Client scope.
`models` checks local inputs on every run and can reuse a healthy generation
from the TUI or `cache warm` when the input inventory and acquisition settings
match, including the date range and pricing. If the cache is unreadable or
invalid, `models` warns on stderr and rebuilds the report from local inputs.
`models` never writes the generation cache. Parsing can write input-record shards.

`cache prune` removes orphaned Inputs and stale decoder contracts.
Unreadable or unclassifiable shards make the explicit maintenance command fail
instead of reporting partial success.

## Pricing lookup

```bash
tokenx pricing lookup claude-sonnet-4-5 --no-spinner
tokenx pricing lookup grok-code --pricing-source openrouter --no-spinner
tokenx pricing lookup claude-sonnet-4-5 --json
tokenx pricing overrides
tokenx pricing overrides --json
```

`--pricing-source` selects a pricing catalog and is distinct from a model's
Provider. Standalone lookup is a catalog query; it does not replay local Input
normalization.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | The command produced its result, including incomplete local usage with explicit Data Health. |
| `1` | Internal, I/O, network, authentication failure, or explicit pricing-refresh diagnostics. |
| `2` | Invalid CLI arguments, option combinations, or runtime environment. |
| `130` | User interruption where supplied by the terminal or child process. |

`--language` and `--offline` are global options and can appear before or after a
subcommand. Other flags belong to the leaf command that executes them and cannot
be placed before that owning subcommand.
