# Repository Guidelines (AGENTS.md)

This document maps each GitHub Actions CI job in `.github/workflows/ci.yaml` to the exact local verification commands so contributors and coding agents maintain local/CI parity.

## Prerequisites

Install JavaScript/TypeScript dependencies with pnpm (matching CI):

```bash
pnpm install --frozen-lockfile --config.strict-dep-builds=false
```

## Local & CI Check Parity

### 1. Protocol & Browser Extension (`ts-and-extension`)

Run Biome lint, TypeScript typecheck, unit/protocol tests, and production extension builds (Chrome + Firefox):

```bash
pnpm run lint
pnpm run typecheck
pnpm run test:ts
pnpm run build:ext -- --production
```

### 2. VS Code Plugin (`vscode-plugin`)

Build the production bundle and package the `.vsix` archive:

```bash
pnpm run package:vscode
```

(`package:vscode` runs `pnpm run build:vscode -- --production` followed by `vsce package --no-dependencies` in `ide-plugins/vscode`.)

### 3. JetBrains Plugin (`jetbrains-plugin`)

Run tests and build the plugin distribution ZIP using Java 21:

```bash
cd ide-plugins/jetbrains
./gradlew test buildPlugin
```

### 4. Rust Relay App (`rust-windows`)

Run the Rust workspace test suite:

```bash
cargo test --manifest-path relay-app/Cargo.toml --workspace
```

(Also available as `pnpm run test:rust`.)

## CI / Release Workflow Guardrails

- Every job in `.github/workflows/ci.yaml` and `.github/workflows/release.yaml` must specify an explicit `timeout-minutes`.
- `.github/workflows/ci.yaml` cancels superseded `pull_request` runs via a top-level `concurrency` group while leaving `main` pushes and `workflow_dispatch` runs uncancelled.
- Do **not** add `cancel-in-progress: true` to `.github/workflows/release.yaml`, as cancelling a tag release mid-flight can leave an incomplete GitHub release.
