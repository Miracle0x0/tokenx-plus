# Configuration

Tokenx keeps all product-owned settings and regenerable state under one
cross-platform product root:

- General settings: `~/.tokenx/settings.json`
- Optional model mappings: `~/.tokenx/model-mappings.toml`
- Override root: `TOKENX_CONFIG_DIR`

## Example

```json
{
  "colorPalette": "blue",
  "timeZone": "Asia/Shanghai",
  "pricingSourceOrder": ["litellm", "openrouter", "models.dev"],
  "defaultClients": ["opencode", "claude"],
  "subscription": {
    "enabled": true,
    "providers": ["codex", "zai", "minimax-token-plan-cn"]
  },
  "scanner": {
    "opencodeDbPaths": [
      "/Users/me/Library/Application Support/opencode/opencode-stable.db"
    ],
    "localMachineLabel": "laptop",
    "machineLabels": {
      "/Users/me/workspace/project-a": "workstation"
    },
    "extraScanPaths": {
      "codex": [
        "/Users/me/workspace/project-a/.codex/sessions"
      ],
      "hermes": [
        "/Users/me/.hermes/profiles/research/state.db"
      ],
      "zed": [
        "/mnt/c/Users/me/AppData/Local/Zed/threads"
      ],
      "warp": [
        "/mnt/c/Users/me/AppData/Local/warp/Warp/data"
      ]
    }
  }
}
```

## Settings

| Setting | Type | Meaning |
| --- | --- | --- |
| `colorPalette` | string | Complete TUI semantic theme, covering surfaces, navigation, selections, metrics, status, and visualizations. Known values include `green`, `halloween`, `teal`, `blue`, `pink`, `purple`, `orange`, `monochrome`, `ylgnbu`, `graphite`, `lagoon`, `dusk`, `inkstone-xuanmo`, `inkstone-xuanmo-dimmed`, `inkstone-xuanzhi`, `inkstone-xuanzhi-dimmed`, `inkstone-canghai`, and `inkstone-qingci`. An explicit `--theme` overrides this saved value. |
| `overviewLogScale` | boolean | Use logarithmic bar heights on Overview for both daily and hourly usage. Defaults to `false` (linear). Press `l` on Overview to toggle and save this setting. |
| `autoRefreshEnabled` | boolean | Enable background TUI refresh of the fixed startup client universe. |
| `autoRefreshMs` | number | Background TUI refresh interval in milliseconds. View changes do not reset it. |
| `defaultClients` | string[] | Default scan scope when no `--client/-c` flag is passed. Reports use it for that invocation; the TUI fixes it as the startup client universe, never as persisted picker selection. |
| `timeZone` | IANA timezone string | Optional calendar authority such as `Asia/Shanghai` or `America/New_York`. When absent, Tokenx resolves the operating system's configured IANA timezone once at startup. Per-shell `TZ` is deliberately ignored. |
| `subscription.enabled` | boolean | Show the remote Subscription tab in the TUI. |
| `subscription.providers` | string[] | Explicit allowlist of subscription providers the TUI may fetch. Empty means cache-display mode. |
| `language` | string | Optional interface language: `en` or `zh-CN`. When absent, the environment (`LC_ALL`, then `LANG`) decides, with `zh*` values mapping to `zh-CN` and everything else to English. In the TUI, `Shift+L` switches immediately between English and Chinese and persists the selected language. On later invocations, an explicit `--language` flag still overrides this saved value; unknown spellings are parse errors. |
| `pricingSourceOrder` | string[] | Complete priority order for `litellm`, `openrouter`, and `models.dev`, each exactly once. Custom overrides remain highest priority. DeepSeek V4 OpenRouter time-period pricing remains a special first choice. |
| `scanner.opencodeDbPaths` | string[] | Authoritative absolute paths to additional current-format OpenCode SQLite database files. Missing, unreadable, relative, or invalid entries fail explicitly. This is the only custom OpenCode scan setting. |
| `scanner.extraScanPaths` | object | Persistent absolute extra scan roots by client id. Relative paths are rejected so acquisition identity cannot depend on the process working directory. |
| `scanner.machineLabels` | object | Maps absolute input-root paths to nonblank machine labels. The longest containing path wins, matching whole path components and resolved symlinks; Windows comparisons ignore ASCII case. Conflicting labels for the same resolved root are errors. Labels do not add scan roots. |
| `scanner.localMachineLabel` | string | Label for inputs outside every machine root; defaults to `local`. Labels are trimmed and must not be blank. |

CLI flags override matching config values for a single invocation. TUI settings
changed interactively, including the language selected with `Shift+L`, are
persisted for future invocations. Saving through a symlinked `settings.json`
atomically replaces its resolved target and preserves the link. An unresolved
target or a target that changes during staging causes an explicit save error.

Settings are strict typed input. Unknown top-level keys and unknown keys inside
`subscription` are parse errors.
Theme names and client ids in `settings.json` use their documented canonical
lowercase spelling; unknown or differently cased strings are parse errors.
`pricingSourceOrder` must list `litellm`, `openrouter`, and `models.dev` exactly
once; unknown, duplicate, or differently cased values are parse errors.
`timeZone` must be a canonical IANA timezone name; POSIX `TZ` expressions and
per-shell overrides are not configuration inputs.
TUI, models, and cache-warm commands read settings once at startup, so a file
edit during execution takes effect together on the next invocation rather than
mixing client, scanner, theme, refresh, or subscription policy from different
reads.

Client labels are defined exclusively by
`crates/tokenx-engine/client-catalog.json`. They cannot be overridden through
local settings.

OpenCode is intentionally not an `extraScanPaths` client. Put each additional
current-format database file in `scanner.opencodeDbPaths`; OpenCode entries in
`scanner.extraScanPaths` are rejected. Automatic discovery treats only
`NotFound` as absent; other discovery I/O failures are reported explicitly.

## Model mappings

Model mappings live in the optional `model-mappings.toml` file under the same
product root as `settings.json`. Generate an editable template with:

```bash
tokenx config init-model-mappings --no-spinner
```

The command creates `~/.tokenx/model-mappings.toml`, or
`${TOKENX_CONFIG_DIR}/model-mappings.toml` when the root is overridden. It lists
the bundled defaults as `#` comments and leaves the override list empty. An
existing file is not overwritten. If the file is absent, the bundled defaults
apply without creating a file.

```toml
include_defaults = true

[[rules]]
pattern = "deepseek-v4.1-*"
model = "deepseek-v4.1-flash"

[[rules]]
pattern = "deepseek-flash"
model = "deepseek-v4.1-flash"
```

These two DeepSeek rules are also bundled defaults. The complete default alias
list is maintained in
[`model-mappings.toml`](../crates/tokenx-engine/model-mappings.toml), including
GPT-5.6/Sol, Kimi, Grok Composer, GLM, LongCat, Gemini, and Claude Opus 5 aliases.

| Field | Default | Meaning |
| --- | --- | --- |
| `include_defaults` | `true` | Append the bundled alias rules after user rules. Set to `false` to replace that list entirely. |
| `rules` | empty | Ordered `[[rules]]` entries with required `pattern` and `model` strings. |
| `rules.pattern` | required | Full-name match, ignoring ASCII case. `*` matches any sequence, including an empty one; all other characters are literal. |
| `rules.model` | required | Final model name used for grouping, display, and [price selection](pricing.md#model-identity-before-pricing). |

User rules run in file order before defaults; the first matching rule wins. Put
specific exceptions before broader wildcards. Each rule is compared against the
raw observation, its terminal model component without a route or `custom:`
prefix, the spelling produced by existing syntax cleanup, and the hyphenated form of a
human-readable label. Syntax cleanup
includes release dates, free-channel tags, recognized reasoning tiers, Claude
version spelling, and Claude's `[1m]` context-window suffix. Syntax cleanup still
applies to unmatched names when `include_defaults = false`. An explicit self-map can
preserve a particular spelling, for example `pattern = "gpt-5.6"` and
`model = "gpt-5.6"`.

The bundled defaults group `Gemini 4 Neon (High)`, `gemini-4-neon-medium`, and
`Gemini Neon` under `gemini-neon`. The same rules group the old and new names
for Hydrogen, Argon, and Carbon under `gemini-hydrogen`, `gemini-argon`, and
`gemini-carbon`, respectively. These four models keep their `gemini-4-*`
price keys in public catalogs and `custom-pricing.json`.

A matched target is used verbatim, without recursively applying another rule
or normalizing it again. The mapped identity is shared by Models, TUI views,
Sessions, and `pricing lookup`. Put custom prices under the model's price key
in `custom-pricing.json`. Models with no matching price remain unpriced.
Grouping dimensions such as Client, Provider, and Workspace continue to split
rows when selected.

The file is read once at command startup. A rule edit takes effect on the next
invocation and invalidates the aggregate Generation cache. Valid input-record
shards preserve raw names and can be reused for remapping and repricing without
reparsing unchanged transcripts. Invalid TOML, unknown fields, missing rule
fields, and blank patterns or targets are explicit configuration errors.

## Environment variables

| Variable | Meaning |
| --- | --- |
| `TOKENX_CONFIG_DIR` | Overrides the general config/cache root used by Tokenx. The value must be absolute. Surrounding whitespace is trimmed; empty and whitespace-only values are treated as unset. |
| `XDG_DATA_HOME` | Selects OpenCode's data root as `<value>/opencode`. Must be absolute when non-empty; empty means unset. Captured at startup and disabled by explicit `--home`. |
| `GEMINI_CLI_HOME` | Selects Gemini CLI sessions under `<value>/.gemini/tmp`. Captured at startup, ignored when blank or when `--home` is explicit. |
| `TOKENX_USAGE_ZAI_CODING_PLAN_API_KEY` | Z.ai/Zhipu GLM Coding Plan quota key. |
| `TOKENX_USAGE_KIMI_CODING_PLAN_API_KEY` | Kimi Coding Plan quota key. |
| `TOKENX_USAGE_MINIMAX_TOKEN_PLAN_CN_KEY` | MiniMax CN Token Plan subscription key. |
| `TOKENX_USAGE_MINIMAX_TOKEN_PLAN_GLOBAL_KEY` | MiniMax Global Token Plan subscription key. |

Automatic input discovery uses the client paths and environment overrides documented in
[`clients.md`](clients.md). `scanner.extraScanPaths` is the sole configuration
for additional recursive input roots; OpenCode uses
`scanner.opencodeDbPaths` instead.
Discovery is scoped to the current process platform and the effective
`--home`. In particular, a Tokenx process running in WSL does not implicitly
scan Windows-mounted homes; add every `/mnt/c/...` source explicitly under the
matching `scanner.extraScanPaths.<client>` key.

`TOKENX_CONFIG_DIR` changes Tokenx's own settings and cache location. It
does not change any client input location.
Conversely, `--home` changes only the home used for built-in client discovery;
it does not redirect settings, custom pricing, or caches away from the Tokenx
product root.

## Cache layout

Regenerable caches live under `${TOKENX_CONFIG_DIR}/cache/` or
`~/.tokenx/cache/`. The files listed in this section can be deleted when you
want a fresh local rebuild:

- `generation.bin`
- `shards/` (input-record cache)
- `pricing-litellm.json`
- `pricing-openrouter.json`
- `pricing-models-dev.json`
- `subscription-usage-cache.json`

Input-record cache writes use the current shard envelope and stable
explicit decoder keys. Shards are reconstructible: writes use a private
temporary file and atomic rename, without a durability barrier per input. If
the shard store becomes unavailable, the current acquisition parses
authoritative inputs without it and reports one cache diagnostic; the next
acquisition retries the store. Ordinary generation loads and
`tokenx cache prune` accept only shards in the format supported by the running
binary. Pruning explicitly traverses the shard directory and removes current
shards whose authoritative input is absent, whose path is not canonical for the
input and decoder contract, or whose source-derived decoder contract is stale.
Traversal and classification complete before deletion; an unknown, future,
truncated, malformed, undecodable, or oversized shard aborts pruning without
deleting anything.

The canonical generation cache is separate from input-record shards. It
contains exactly one immutable `Generation`: acquisition configuration, Client
universe, source fingerprint, `FrozenUsageIndex`, Sessions, `InputFootprint`, Data
Health, and pricing diagnostics. Models never writes it; use
`tokenx cache warm` when you intentionally want to prebuild the complete
all-date generation. Its authenticated envelope is streamed through a durable
atomic replacement and rejects bodies larger than 256 MiB before allocation.

## Subscription providers

Canonical `subscription.providers` ids:

```text
claude
codex
zai
grok
kimi-coding-plan-key
kimi-coding-plan-credential
minimax-token-plan-cn
minimax-token-plan-global
```

`subscription.providers` is a typed allowlist. Unknown or duplicate ids make
`settings.json` invalid; they are never ignored or silently deduplicated.

Codex subscription usage reads the currently authenticated account from
exactly `~/.codex/auth.json`. Tokenx reads only the access token and account
id required for the quota request.

Grok Build subscription usage reads exactly `~/.grok/auth.json`, requires one
usable `https://auth.x.ai::*` account entry, and queries the provider quota
backend directly. Tokenx does not invoke the Grok executable.

Kimi Coding Plan is exposed as two independent providers.
`kimi-coding-plan-key` reads only
`TOKENX_USAGE_KIMI_CODING_PLAN_API_KEY` and displays
`Kimi Coding Plan (key)`. `kimi-coding-plan-credential` reads only
`~/.kimi-code/credentials/kimi-code.json` and displays
`Kimi Coding Plan (credential)`. Its credential path is fixed.

MiniMax CN and Global are distinct subscription products. Their TUI provider
labels are `MiniMax Token Plan CN` and `MiniMax Token Plan Global`; neither
region is an account identity.

The normalized subscription cache uses schema
`tokenx.subscription-usage`, version `1`, and a five-minute freshness window.
Each output stores the canonical provider id from `subscription.providers`;
human-readable labels are derived when the output is rendered.
Wrong-schema, wrong-version, malformed, and I/O failures are explicit cache
errors; an entry older than five minutes is an ordinary miss. Neither condition
causes a remote request when `subscription.providers` is empty.
