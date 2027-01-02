# Local clients and inputs

`crates/tokenx-engine/client-catalog.json` is the canonical client-ID catalog.
The registered vertical integration and decoder schema for each ID are authoritative for
discovery and parsing. This page is the current user-facing map of that
executable contract.

Execute one registered integration and inspect its Data Health with:

```bash
bun run cli -- models --client codex --json --no-spinner
```

For an installed binary, replace `bun run cli --` with `tokenx`. The catalog,
registered integrations, and table below define discovery; runtime input failures
are reported by Models Data Health and the TUI rather than by a second path
inventory.

Every built-in input root in the table is a fixed platform path beneath the
current home directory unless the row documents an environment override. `**`
means recursive discovery under the stated root.

## Current discovery table

| ID | Display name | Current local inputs | Input semantics |
| --- | --- | --- | --- |
| `opencode` | OpenCode | `$XDG_DATA_HOME/opencode/` when non-empty, otherwise `~/.local/share/opencode/`; `opencode.db` and `opencode-<channel>.db`; direct files from `scanner.opencodeDbPaths` | Reads both `message` and `session_message` with committed WAL state, resolves `session`/`session_v2` metadata and nested model identity, and deduplicates copied usage without merging conflicting message IDs. See [OpenCode accounting](adr/0021-opencode-sqlite-schemas-and-discovery.md). |
| `claude` | Claude | `~/.claude/projects/**/*.jsonl[.zst]`; `~/.claude/transcripts/**/*.jsonl[.zst]`; OpenCode databases as ownership evidence | Prefers a live transcript over its compressed sibling. Reads assistant and advisor usage plus the last `cost-state.modelUsage` snapshot, deduplicates message/request IDs across files, and adds only snapshot tokens not represented by assistant or advisor usage. OpenCode-owned native sessions and their nested subagents are excluded even for `--client claude`; see [ownership](adr/0038-opencode-claude-session-ownership.md). Tool output and request replay records add no usage. Snapshot-only tokens use the session start time and add no message or turn count. Explicit cache-split input takes precedence over bare prompt snapshots. See [Claude Code fields and accounting](facts/claude-code.md). |
| `codex` | Codex | `~/.codex/sessions/**/*.jsonl[.zst]`; `~/.codex/archived_sessions/**/*.jsonl[.zst]` | Reads plain and Zstandard-compressed session events, separates inclusive input into ordinary input, cache read, and cache write, and deduplicates across files. `world_state.state.model` supplies an initial model until explicit turn or usage evidence establishes one. Plain logs support append parsing; unchanged archives reuse parsed records without decompression. See [Codex token usage](facts/codex.md). |
| `gemini` | Gemini CLI | `$GEMINI_CLI_HOME/.gemini/tmp` when set and nonblank, otherwise `~/.gemini/tmp`. Reads `<named-project>/chats/session-*.json` and `session-*.jsonl` there. | Requires `.project_root` in each named project directory and uses it as workspace identity. |
| `amp` | Amp | `~/.local/share/amp/threads/**/T-*.json` | Reconciles ledger events with assistant message usage. For each recorded thread ID, counts the most recently modified copy with valid usage across all roots. Equal modification times favor the first path in lexical order. |
| `droid` | Droid | `~/.factory/sessions/**/*.settings.json` with the session event stream and Mission metadata beside it | Reads Factory session usage, workspace metadata, and agent-role attribution from the related provider artifacts. |
| `openclaw` | OpenClaw | `~/.openclaw/agents/**/*.jsonl`, including `.jsonl.deleted.*` and `.jsonl.reset.*` copies | Reads token-bearing transcripts and derives the session ID from the filename. |
| `pi` | Pi | `~/.pi/agent/sessions/**/*.jsonl` | Reads assistant/tool-result usage and standalone usage, compaction, and branch-summary calls. Missing models are reported; costs use Tokenx pricing. |
| `omp` | OMP | `~/.omp/agent/sessions/**/*.jsonl` | Reads OMP agent usage, deduplicates copied responses across forked sessions, and identifies child sessions from parent transcripts, standard session directory names, or a named agent in `session_init`. See [OMP identity semantics](adr/0020-omp-message-and-session-identity.md). |
| `kimi` | Kimi | `~/.kimi-code/sessions/**/agents/*/wire.jsonl` | Reads ordered per-agent `usage.record` events and reconciles each model alias with its applicable `llm.request` or current config entry. |
| `qwen` | Qwen | `~/.qwen/projects/**/*.jsonl` | Splits cached tokens out of the inclusive prompt; recorded totals distinguish inclusive OpenAI-compatible reasoning from additive Gemini reasoning. An explicit zero total with positive candidates retains reasoning inside candidates; a missing total keeps the additive split. |
| `roocode` | Roo Code | Platform VS Code `User/globalStorage/rooveterinaryinc.roo-cline/tasks/**/ui_messages.json`: `~/.config/Code` (Linux), `~/Library/Application Support/Code` (macOS), `~/AppData/Roaming/Code` (Windows); `~/.vscode-server/data/User/globalStorage/rooveterinaryinc.roo-cline/tasks/**/ui_messages.json` | Splits cache reads and writes out of inclusive `tokensIn`; explicit routing/model metadata takes precedence over inferred provider identity. See [Roo Code accounting](adr/0032-roocode-current-task-usage.md). |
| `mux` | Mux | `~/.mux/sessions/**/session-usage.json` | Reads per-session model usage summaries and applies stable record deduplication. |
| `kilo` | Kilo | `~/.local/share/kilo/kilo.db` | Reads the Kilo SQLite store with committed WAL state for all Kilo frontends using that data environment. |
| `hermes` | Hermes | `~/.hermes/state.db` and adjacent `logs/agent.log*`; extra profile databases from `scanner.extraScanPaths` | Uses per-model database totals when present and matches logged calls to their recorded times. Unrepresented usage stays at session start; duplicate databases prefer broader logged-date coverage only when totals agree. See [Hermes accounting](adr/0035-hermes-recorded-call-times.md). |
| `copilot` | Copilot | `~/.copilot/otel/*.jsonl` | Reads workspace evidence from OTEL spans, logs and resources, preferring directories over project names and repository identities. VS Code response matches provide local workspace metadata. An explicit cross-environment OTEL root may derive metadata only from that root's same home. |
| `goose` | Goose | Linux `~/.local/share/goose/sessions/sessions.db`; macOS `~/Library/Application Support/goose/sessions/sessions.db`; Windows `~\AppData\Roaming\Block\goose\data\sessions\sessions.db` | Dates calls from `usage_ledger` in the same SQLite snapshot as session totals. Uncovered and carried-forward usage stays at session creation. Contradictory ledgers are diagnosed and leave session totals intact. |
| `codebuff` | Codebuff | `~/.config/{manicode,manicode-dev,manicode-staging}/projects/**/chat-messages.json` | Reads Codebuff conversation token records. |
| `codebuddy` | CodeBuddy | `~/.codebuddy/projects/**/*.jsonl`; on Windows, CodeBuddy IDE and VS Code extension `*.log` trees under `AppData` | Reads assistant/function-call and final agent usage and deduplicates mirrored records. Explicit cache misses supply uncached input. When the reported total equals prompt plus output, cache reads are bounded by and split out of the prompt. Other-platform or cross-environment log trees require `scanner.extraScanPaths.codebuddy`. |
| `antigravity` | Antigravity | Under `~/.gemini/{antigravity,antigravity-cli,antigravity-ide,antigravity-insiders,antigravity-acp}/`, reads `conversations/**/*.db`, `brain/<session>/.system_generated/logs/transcript{,_full}.jsonl` and `brain/<parent>/.system_generated/subagents/<child>.json` | A session database supplies generation counters, planner-step times, and committed WAL state. Transcript-only sessions use recorded model replies. Child trajectories and local parent subagent descriptors identify agent types and instances. Response IDs identify database copies. Without an ID, the session, index and generation payload distinguish independently appended rows. Transcript copies use session-scoped step indices. See [Antigravity accounting](adr/0041-antigravity-local-history.md). |
| `zed` | Zed Agent | `~/.local/share/zed/threads/threads.db`; fixed macOS and Windows application-data equivalents | Reads hosted Zed assistant usage from SQLite with committed WAL state and excludes external-agent records by ownership fields. |
| `zcode` | ZCode | `~/.zcode/cli/db/db.sqlite`; `~/.zcode/projects/**/*.jsonl` | Reads v2 model usage from the WAL-aware SQLite store and legacy Z.ai ADE assistant usage from project transcripts. |
| `kiro` | Kiro | `~/.kiro/sessions/cli/**/*.json` with optional `.jsonl` sidecars; platform `kiro-cli/data.sqlite3`; Kiro `globalStorage/kiro.kiroagent` session snapshots | IDE snapshots require top-level `messages`, `session_id`, `model` and `timestamp`. SQLite snapshot percentages fill missing history readings only when both request and message IDs match uniquely. |
| `junie` | Junie | `~/.junie/sessions/**/events.jsonl` | Reads JetBrains Junie session events and token usage. |
| `warp` | Warp | Platform `warp.sqlite` roots listed under [Warp local token parsing](#warp-local-token-parsing) | Reads local conversation/model token totals from SQLite with committed WAL state. |
| `cline` | Cline | `~/.cline/data/sessions/**/*.messages.json` | Reads the SDK v1 messages envelope and optional root manifest workspace metadata. |
| `commandcode` | Command Code | `~/.commandcode/projects/**/*.jsonl` with optional same-stem `.meta.json` sidecars | Version 3 uses recorded assistant usage and active branch model changes, subtracts cache reads and writes from inclusive prompts and counts forked copies once. For flat transcripts, estimates tokens using the session metadata model; otherwise the record uses the explicit unpriced `commandcode-model-unknown` identity. The current global config never relabels historical sessions. |
| `grok` | Grok | `~/.grok/sessions/**/updates.jsonl` with optional `summary.json` and `events.jsonl` siblings; `~/.grok/agent-host/sessions/<session-id>/usage.json` with `meta.json` and `grok-session-model` | Uses the newest agent-host snapshot per session directory, reconciling dated turns with the remaining session buckets. Ignores legacy `usage.json` companions. Reads completed-turn token and per-model breakdowns, deduplicates prompt snapshots, and preserves cumulative-only turns without counting completed turns twice. Unknown or multiple call counts retain aggregate pricing scope. |
| `dsh` | DeepSeek Harness | `$DSH_HOME/sessions/**` when `DSH_HOME` is non-empty, otherwise `~/.dsh/sessions/**`; `session.v4.jsonl[.zstd]`, `session.v3.jsonl[.zstd]`, and `session.jsonl[.zstd]` | Streams plain and concatenated Zstandard logs, retaining complete records and reporting partial input on interruption. Reads assistant settlements, reported retry usage, and compaction summaries; selects the newest supported generation, separates reasoning from inclusive output, and excludes inherited fork usage. |

## DeepSeek Harness local token parsing

Within one session directory, a v4 transcript supersedes v3 and unversioned
transcripts retained by Harness migration; v3 supersedes unversioned transcripts.
An unreadable selected artifact is reported in Data Health; superseded artifacts
cannot supply replacement usage.
Plain JSONL and Zstandard framing are detected from the file contents.

Assistant messages use `data.usage` when present. Otherwise, assistant messages
and attempts use the last usage chunk in their embedded stream. V3 and v4
settlements for the same turn and step replace the preceding usage sample;
`llm/retry-started` separates independently billed attempts. Attempts without
reported usage do not invent token counts. Reasoning tokens are separated from
the inclusive output total. Model attribution uses the provider-served response
model when present, then the message source model, then the request header.

For v3 and v4 sessions with `isSeeded: true`, the last `session/end-seed` event
carrying `data.inherited: true` marks the inherited prefix to exclude. Ordinary resume
markers do not exclude earlier usage from the same session. A seeded session
without its inherited boundary is an explicit input error. Unversioned
transcripts retain their `seedLength` prefix rule.

## Scanner extensions

Persistent recursive roots use `scanner.extraScanPaths` in
`settings.json`. Keys must be IDs from the table and paths must be non-empty:

```json
{
  "scanner": {
    "extraScanPaths": {
      "codex": [
        "/srv/imports/codex/sessions"
      ],
      "gemini": [
        "/srv/imports/gemini/tmp"
      ],
      "warp": [
        "/mnt/c/Users/me/AppData/Local/warp/Warp/data"
      ]
    }
  }
}
```

Generic extra roots are accepted for every table ID except `opencode`.
OpenCode accepts explicit database files instead:

```json
{
  "scanner": {
    "opencodeDbPaths": [
      "/srv/opencode/opencode-team.db"
    ]
  }
}
```

Each `opencodeDbPaths` entry is an authoritative input. A missing file, a
non-file path, an unreadable database, or a schema mismatch is reported through
Data Health. Automatic OpenCode discovery selects only `opencode.db` and
`opencode-<channel>.db`. The OpenCode XDG root is captured once at startup and
participates in generation-cache identity; a non-empty `XDG_DATA_HOME` must be
absolute. Legacy `storage/message` JSON files are not scanned.

Extra roots use the same filename and schema rules as the integration's default
root; they do not broaden accepted formats. Canonical paths are deduplicated
before parsing. An explicit `--home` resolves the same built-in layout beneath
the supplied home and disables environment-root overrides; configured extra
roots remain additional inputs.

## Shared parsing and health rules

Discovery treats an absent built-in root as no local input. Other traversal
errors are input failures. A discovered unit that cannot be opened, queried,
snapshotted, or parsed is unavailable or partial in Data Health; it is not
reported as a clean empty input. Record-level schema failures are counted as
rejections while valid records from the same input remain usable when parsing
can continue.

Integrations require the identity, model, session, timestamp, and token fields
defined by their current schema. Timestamps and token counts must be finite,
representable, and semantically valid for that schema. Provider is optional
usage attribution: Tokenx infers it from a valid model when possible and uses
`unknown` otherwise.

## Warp local token parsing

Warp discovery selects these provider data directories:

- Linux and FreeBSD:
  `~/.local/state/{warp-terminal,warp-terminal-preview,warp-terminal-dev,warp-terminal-local,warp-oss}/warp.sqlite`;
- macOS: `warp.sqlite` beneath
  `~/Library/Group Containers/2BBY89MBSN.dev.warp/Library/Application Support`
  or `~/Library/Application Support`, in
  `{dev.warp.Warp-Stable,dev.warp.Warp,dev.warp.Warp-Preview,dev.warp.Warp-Dev,dev.warp.Warp-Local,dev.warp.WarpOss}`;
- Windows:
  `~\AppData\Local\warp\{Warp,WarpPreview,WarpDev,WarpLocal,WarpOss}\data\warp.sqlite`.

The Warp integration opens each discovered `warp.sqlite` read-only with its
committed WAL state. It reads `agent_conversations.conversation_data`, emits one
usage row for each positive conversation/model token total, and uses
`last_modified_at` as the report timestamp. Each row requires a
conversation ID, model ID, valid timestamp, and integer token total.

For each `conversation_usage_metadata.token_usage` entry, the authoritative
total is the checked sum of `warp_tokens`, `byok_tokens`, and
`custom_endpoint_tokens`. A missing or null counter contributes zero; a
non-integer, negative, or overflowing counter rejects that entry. This local
acquisition does not call a Warp account or synchronization service.

Warp stores these entries as total-token aggregates rather than input, output,
cache, and reasoning buckets. Tokenx applies the fixed total-only allocation
to the complete set of accepted rows, then performs ordinary pricing and report
aggregation.
