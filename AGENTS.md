# AGENTS.md

Guidelines for developing and verifying changes in the **ClipRelay** monorepo.

## Repository Structure

- `protocol/` — `CR-ARCHIVE-V1` protocol specification, TypeScript encoder/decoder, and cross-language golden vectors.
- `browser-extension/` — Chrome / Edge / Brave / Firefox MV3 browser extension.
- `ide-plugins/vscode/` — VS Code extension.
- `ide-plugins/jetbrains/` — JetBrains IDE plugin (Gradle / Kotlin).
- `relay-app/` — Rust Cargo workspace (`crates/relay-core`, `crates/relay-cpui`, `crates/relay-tauri`).

## Local & CI Verification Commands

Always run the matching checks below before committing or opening a pull request so local runs match `.github/workflows/ci.yaml` and `.github/workflows/release.yaml`:

### Rust (`relay-app/`)

```bash
# Format all Rust crates in relay-app
pnpm run fmt:rust
# Equivalent: cargo fmt --manifest-path relay-app/Cargo.toml --all

# Check Rust formatting (CI gate)
pnpm run fmt:rust:check
# Equivalent: cargo fmt --manifest-path relay-app/Cargo.toml --all -- --check

# Lint all Rust workspace targets with Clippy, denying all warnings (CI gate)
pnpm run lint:rust
# Equivalent: cargo clippy --manifest-path relay-app/Cargo.toml --workspace --all-targets -- -D warnings

# Run all Rust unit, integration, offscreen CPUI, and cross-language golden tests (CI gate)
pnpm run test:rust
# Equivalent: cargo test --manifest-path relay-app/Cargo.toml --workspace
```

> **Windows-specific note**: `relay-core` (`windows-sys`), `relay-cpui` (`winresource`), and `relay-tauri` (`tauri` / `rfd`) target Windows in CI (`windows-latest`). On Linux without GTK/WebKit system packages, you can still check `relay-core` and `relay-cpui` locally with `-p relay-core -p relay-cpui`, while full workspace Clippy and release builds run on `windows-latest` in CI.

### TypeScript, Extension & VS Code Plugin

```bash
# Biome lint & formatting check (CI gate)
pnpm run lint

# Auto-fix Biome lint & formatting issues
pnpm run lint:fix

# TypeScript typecheck (CI gate)
pnpm run typecheck

# Protocol, extension, and VS Code plugin tests (CI gate)
pnpm run test:ts

# Production build for extensions and VS Code plugin (CI gate)
pnpm run build:all -- --production
```

### Combined Test Suite

```bash
pnpm run test:all
```

## Coding & Quality Standards

- Keep Rust code formatted with `cargo fmt` and warning-free under `cargo clippy --workspace --all-targets -- -D warnings`. Do not disable lints globally or weaken CI checks.
- Keep TypeScript/JSON/CSS code clean under Biome (`pnpm run lint`) and `tsc --noEmit` (`pnpm run typecheck`).
- Do not commit untracked build artifacts or `relay-app/Cargo.lock` if not tracked by the repository.
