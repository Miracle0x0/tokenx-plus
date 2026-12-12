# Development and testing

Tokenx is a Rust workspace with Bun-managed JavaScript packages.

## Layout

```text
crates/
  tokenx-engine/        parsing, scanning, aggregation, pricing, session readers
  tokenx/               binary, CLI, TUI, subscriptions, integration tests

packages/
  tokenx/               @juya-ai/tokenx TypeScript launcher
  tokenx-*/             @juya-ai/tokenx-* native package manifests

docs/
  adr/                  architecture decisions
  releases.md           release and recovery procedure
```

## Build

Install the exact JavaScript dependency graph and build release artifacts:

```bash
bun install --frozen-lockfile
bun run build
```

For the development feedback loop:

```bash
bun run check
bun run build:dev
cargo run --locked -p tokenx -- models --no-spinner
```

For narrower release builds and launcher checks:

```bash
bun run build:native
bun run build:launcher
bun run cli -- models --no-spinner
```

Linux x86-64 GNU builds use the same entrypoint locally and in the native build
and release workflows. Install the latest cargo-zigbuild, with Zig and Python 3
available on PATH, then build:

```bash
cargo install --locked cargo-zigbuild
bash scripts/build-linux-gnu.sh
```

The binary is written to `target/x86_64-unknown-linux-gnu/release/tokenx`.
The final linker adapter removes only `-Wl,-O1`, which Zig ignores with a
deprecation warning, including when Rust uses a linker response file. It delegates
to cargo-zigbuild's resolved linker and preserves all other arguments, diagnostics
and exit status. Rust optimization, LTO, target CPU and ABI selection are unchanged.

## Test

Before pushing the final commit, including a version-only commit, run the local
CI suite. Install `cargo-audit` 0.22.2, Gitleaks 8.30.1, and `uvx` alongside the
Rust and Bun toolchains; the suite resolves Zizmor 1.28.0 through `uvx`.

```bash
bun run check:ci
```

This runs the Rust checks, development and release builds, release tooling,
launcher tests, and security checks. RustSec is refreshed at the end; rerun the
suite after changing the final commit. Coverage instrumentation, hosted CodSpeed
uploads, and native builds for other platforms remain separate CI jobs.

Enable the repository's pre-commit hook in each checkout:

```bash
git config --local core.hooksPath .githooks
```

The hook runs the suite against a temporary worktree populated from the Git
index and scans the staged files with Gitleaks. It reuses the local Cargo target
directory, preserves unstaged edits, and blocks the commit on a failed check.
Run `bun run check:ci` again on the final commit before pushing so the dependency
audit uses the latest advisory database.

For focused development checks:

```bash
cargo test --locked --workspace --all-features
cargo clippy --locked --workspace --all-features -- -D warnings
cargo fmt --all -- --check
bun run test:release-tooling
bun run test:launchers
```

When running Tokenx from automation, pass `--no-spinner` unless spinner behavior is under test.

Automated tests use temporary directories and synthetic fixtures. The optional
catalog check reads only the explicitly supplied pricing cache directory:

```bash
cargo run --locked -p tokenx-engine --example check_pricing_catalog -- /path/to/pricing-cache
```

The launcher test builds the TypeScript launcher and native binary, packs every npm platform package, checks exact tarball contents, installs local tarballs, and verifies Node and Bun execution. Use `TOKENX_SMOKE_BUILD_PROFILE=release` for release-binary coverage.

## Security checks

The Security workflow runs RustSec, Gitleaks, and Zizmor. Equivalent local checks are:

```bash
gitleaks git --no-banner --redact --log-opts=--all
uvx --from zizmor==1.28.0 zizmor --pedantic --no-online-audits --min-severity medium .github
cargo audit --deny warnings
```

`.cargo/audit.toml` records the single maintenance-only `bincode 1` exception. Bincode defines the current cache wire format, so replacing it requires a deliberate versioned cache migration.

## Package licenses

GitHub Release archives include `LICENSE`, `NOTICE`, and the license and copyright notices for Rust crates distributed inside the compiled binary. The repository tracks one canonical `THIRD_PARTY_LICENSES.html` at its root; `scripts/package-release.py` includes it in every native archive. The retained npm launcher workspace uses `scripts/stage-npm-package-files.sh` for local package validation; generated platform copies must not be tracked.

Install the pinned generator and refresh the canonical report after dependency changes:

```bash
cargo install cargo-about --locked --version 0.9.1 --features cli
bun run licenses:generate
bash scripts/check-npm-package-files.sh
```

Commit the root `THIRD_PARTY_LICENSES.html` together with the dependency change. The generator also synchronizes the tracked `LICENSE` and `NOTICE` package files.

## Performance benchmarks

Engine microbenchmarks use `codspeed-criterion-compat` and run through `.github/workflows/codspeed.yml`. The workflow authenticates with GitHub OIDC and does not require a long-lived `CODSPEED_TOKEN`.

The `parsing` benchmark measures cold acquisition of synthetic Codex response
histories with and without late counters at increasing lengths, and DSH
records with large message bodies. Each iteration uses a fresh record-cache
directory so cache hits cannot hide decoder
regressions. Input discovery, fixture setup, and cache and worker cleanup are
outside the timed build. Run it locally with
`cargo bench --locked -p tokenx-engine --bench parsing`.

Use `target/release/tokenx` for startup, acquisition, and comparative RSS benchmarks.
The automated Copilot memory regression uses the test profile to check a broad RSS
budget and cold/warm cache correctness; its timing is not a performance baseline.
Every new repository must be imported into CodSpeed settings and authorized for
the CodSpeed GitHub App before its workflow can publish a baseline.

For local end-to-end acquisition measurements, `scripts/measure-scan-performance.sh` requires `jq` and GNU time. It prefers `gtime`; otherwise it uses `/usr/bin/time` only after checking support for GNU `-f` and `-o`.

## Client identity

Client identity is catalog-driven. Update `crates/tokenx-engine/client-catalog.json` when adding or renaming a client; the Rust build script validates the catalog and generates compiled identity data.

## Releases

Use `bun run release:bump -- <major|minor|patch|version>` to update every Rust, Bun, and npm release manifest together. The standard path is a version-only pull request; merging it to the default branch triggers native release builds, the version tag, and the GitHub Release. See [the release process](releases.md).

## Documentation changes

Keep `README.md` as the concise product entry page and synchronize `README.zh-cn.md` whenever its structure or claims change. Put detailed command, client, pricing, configuration, and development material under `docs/`.

If a client list becomes repetitive, link to `docs/clients.md` or generate it from `crates/tokenx-engine/client-catalog.json` rather than maintaining another manual catalog.
