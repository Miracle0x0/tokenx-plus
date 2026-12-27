# Tokenx

[English](README.md) | [简体中文](README.zh-cn.md)

> Local AI coding-client usage accounting with explicit data semantics and predictable resource use on large transcript collections.

Tokenx reads token-bearing records from local AI coding clients and presents them through an interactive TUI or deterministic CLI output. Local transcripts and databases stay on the machine; only the optional Subscription view contacts provider account services.

## Install

Download the archive for your platform from [GitHub Releases](https://github.com/Miracle0x0/tokenx-plus/releases/latest), extract it, and place `tokenx` (`tokenx.exe` on Windows) on your `PATH`. Prebuilt archives support macOS on Apple silicon, Linux x64 with glibc, and Windows x64.

Other targets can build from source with a stable Rust toolchain:

```bash
git clone https://github.com/Miracle0x0/tokenx-plus.git
cd tokenx-plus
cargo build --locked --release -p tokenx
./target/release/tokenx
```

## Use

```bash
# Interactive TUI
tokenx
tokenx tui --tab models

# Script-friendly usage projection
tokenx models --no-spinner
tokenx models --json --no-spinner
tokenx models --offline --json --no-spinner
tokenx models --client codex --group-by client,provider,model --no-spinner
tokenx models --group-by machine,model --json --no-spinner

# Date filters
tokenx tui --client opencode,claude --week
tokenx models --since 2026-01-01 --until 2026-01-31 --no-spinner

# Pricing catalog
tokenx pricing lookup claude-sonnet-4-5 --no-spinner
tokenx pricing refresh --no-spinner
tokenx pricing overrides --json

# Editable model aliases for grouping and pricing
tokenx config init-model-mappings --no-spinner
```

When running from source, replace `tokenx` with `./target/release/tokenx` (Windows: `target\release\tokenx.exe`).

## Behavior

- **Local usage remains local.** Costs require recorded tokens. For Haiku 5.5 aggregates whose request tiers are unknown, Tokenx can use the [remaining Claude Code snapshot amount](docs/pricing.md#haiku-55-prompt-length-pricing). Credits, balances, and cost-only rows are excluded.
- **Failures remain visible.** Unreadable inputs, rejected records, unknown attribution, and unmatched pricing appear as errors or Data Health diagnostics instead of guessed success.
- **Identity is stable.** One generated client catalog defines command IDs, display names, integration bindings, caches, and projections.
- **Views share one generation.** CLI Models and TUI views project the same immutable acquisition result; changing a view, including configured machine grouping, does not rescan inputs.
- **Caches are disposable.** Input shards and the generation cache accelerate reads but never replace authoritative client data.

## Supported clients

Tokenx supports local data from OpenCode, Claude Code, Codex, Gemini CLI, Amp, and many other coding clients. The executable catalog is `crates/tokenx-engine/client-catalog.json`; see [supported clients and data locations](docs/clients.md) for the complete current list, platform paths, schema boundaries, and Data Health behavior.

## Pricing

Tokenx canonicalizes model IDs before grouping and pricing, with optional user overrides in [`model-mappings.toml`](docs/configuration.md#model-mappings). Exact custom prices are checked first, followed by exact matches from the configured public catalogs. Prefix, substring, and fuzzy price guesses are not used. Recorded Codex service tiers select their corresponding catalog rates. Missing model or tier rates keep token usage with no derived cost; unavailable tier pricing produces an explicit warning. JSON reports retain the selected price sources and distinguish complete zero-price estimates from unpriced usage.

See [pricing semantics](docs/pricing.md) for catalog precedence, total-only token allocation, and cost boundaries.

## Documentation

- [Supported clients and data locations](docs/clients.md)
- [CLI usage](docs/cli.md)
- [Configuration](docs/configuration.md)
- [Pricing semantics](docs/pricing.md)
- [Development and testing](docs/development.md)
- [Release process](docs/releases.md)
- [Architecture decisions](docs/adr/README.md)

## License and attribution

Tokenx originated from [Tokscale](https://github.com/junhoyeo/tokscale) by Junho Yeo and retains its MIT attribution. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
