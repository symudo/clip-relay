# AGENTS.md

Repository guidance and local verification commands for contributors and coding agents.

## Repository Layout

- `protocol/ts/`: Shared TypeScript `CR-ARCHIVE-V1` envelope codec, ZIP reader/writer, and cross-language protocol helpers.
- `browser-extension/`: Chrome / Edge / Brave and Firefox MV3 browser extension (`src/`, `manifests/`).
- `ide-plugins/vscode/`: VS Code extension (`clip-relay-vscode`).
- `ide-plugins/jetbrains/`: JetBrains Platform plugin (Kotlin/Gradle).
- `relay-app/`: 3-crate Rust workspace (`relay-core`, `relay-cpui`, `relay-reader`) building `clip-relay` and `clip-relay-reader`, pinned via `relay-app/Cargo.lock`.
- `scripts/` and `test/`: Build orchestration and Node TypeScript test suites.
- `.github/workflows/ci.yaml`: Parallel CI jobs (`ts-and-extension`, `vscode-plugin`, `jetbrains-plugin`, `rust-windows`) gating `bundle`.
- `.github/workflows/release.yaml`: Tagged (`v*`) release workflow with manifest version verification, locked Rust builds with `rustfmt`/`clippy` gates, `SHA256SUMS.txt`, and build provenance attestation.

## Local Verification Commands

```bash
# Install Node dependencies (simple-git-hooks auto-skips when CI is set)
pnpm install --frozen-lockfile

# Strict Biome lint & format check (fails on errors and warnings)
pnpm run lint

# TypeScript type checking, Node unit tests, and extension production build
pnpm run typecheck
pnpm run test:ts
pnpm run build:ext -- --production

# Bundle and package the VS Code extension (.vsix)
pnpm run package:vscode

# Rust formatting, clippy (-D warnings), and locked workspace tests
pnpm run fmt:rust
pnpm run lint:rust
pnpm run test:rust

# Locked release build for the desktop binaries
cargo build --manifest-path relay-app/Cargo.toml --release --locked --bin clip-relay --bin clip-relay-reader

# Run JetBrains JUnit tests and build plugin ZIP
cd ide-plugins/jetbrains && ./gradlew test buildPlugin
```

## Release Preflight & Lockfile Maintenance

- Before pushing a `vX.Y.Z` tag, verify that all 6 version manifests match `X.Y.Z`:
  `package.json`, `browser-extension/manifests/manifest.chrome.json`, `browser-extension/manifests/manifest.firefox.json`, `ide-plugins/vscode/package.json`, `relay-app/Cargo.toml`, and `ide-plugins/jetbrains/build.gradle.kts`.
- Because CI, release, and local Rust scripts enforce `--locked`, any edit to `[workspace.package].version` or crate dependencies in `relay-app/` requires refreshing and committing `relay-app/Cargo.lock`:

```bash
cargo update --workspace --manifest-path relay-app/Cargo.toml
```

## Conventions

- **TypeScript / JS / CSS / HTML**: Biome runs with the full `"recommended"` preset and `--error-on-warnings`. Run `pnpm run lint:fix` for local autofixes and resolve underlying diagnostics instead of disabling recommended rules.
- **Pre-commit Hooks**: `simple-git-hooks` + `lint-staged` automatically format and check staged files on commit; the `prepare` script skips hook installation when `CI` is truthy.
- **Rust**: Keep `relay-app/Cargo.lock` committed and up to date. All workspace crates must pass `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and `cargo test --workspace --locked`.
