# AGENTS.md

Instructions and local verification commands for working in `symudo/clip-relay`.

## Repository Layout

- `protocol/` — `CR-ARCHIVE-V1` protocol specification, TypeScript codec, in-memory ZIP library, and cross-language golden vectors.
- `relay-app/` — Rust Cargo workspace (`crates/relay-core`, `crates/relay-cpui` -> `clip-relay.exe`, `crates/relay-tauri` -> `clip-relay-webview.exe`).
- `browser-extension/` — Chrome/Edge/Brave & Firefox MV3 browser extension.
- `ide-plugins/vscode/` — VS Code extension (`.vsix`).
- `ide-plugins/jetbrains/` — JetBrains IDE plugin (`.zip`, Gradle/Kotlin).
- `.github/workflows/` — CI (`ci.yaml`) and tagged release (`release.yaml`) workflows.

## Local CI Parity Commands

Run these commands from the repository root before opening a pull request or tagging a release:

```bash
# Install Node/TypeScript workspace dependencies
pnpm install --frozen-lockfile --config.strict-dep-builds=false

# Lint (Biome) and TypeScript typecheck
pnpm run lint
pnpm run typecheck

# TypeScript tests (protocol, browser extension, VS Code)
pnpm run test:ts

# Rust workspace tests (relay-core, relay-cpui, relay-tauri)
pnpm run test:rust
# Equivalent to: cargo test --manifest-path relay-app/Cargo.toml --workspace

# Run both TypeScript and Rust test suites
pnpm run test:all

# Production builds & packaging
pnpm run build:all -- --production
pnpm run package:vscode
(cd ide-plugins/jetbrains && ./gradlew test buildPlugin)
cargo build --manifest-path relay-app/Cargo.toml --release --bin clip-relay --bin clip-relay-webview
```

## Release Preflight: Seven-Manifest Version Consistency Check

Before pushing a `v*` tag, verify that all seven version manifests match the target release version (without the leading `v`):

```bash
TAG_VER="1.2.2" # replace with target version, e.g. ${GITHUB_REF_NAME#v}
node -e '
  const fs = require("fs");
  const ver = process.argv[1];
  const checks = [
    ["package.json", JSON.parse(fs.readFileSync("package.json", "utf8")).version],
    ["relay-app/crates/relay-tauri/tauri.conf.json", JSON.parse(fs.readFileSync("relay-app/crates/relay-tauri/tauri.conf.json", "utf8")).version],
    ["browser-extension/manifests/manifest.chrome.json", JSON.parse(fs.readFileSync("browser-extension/manifests/manifest.chrome.json", "utf8")).version],
    ["browser-extension/manifests/manifest.firefox.json", JSON.parse(fs.readFileSync("browser-extension/manifests/manifest.firefox.json", "utf8")).version],
    ["ide-plugins/vscode/package.json", JSON.parse(fs.readFileSync("ide-plugins/vscode/package.json", "utf8")).version],
    ["relay-app/Cargo.toml", (fs.readFileSync("relay-app/Cargo.toml", "utf8").match(/^version\s*=\s*"([^"]+)"/m) || [])[1]],
    ["ide-plugins/jetbrains/build.gradle.kts", (fs.readFileSync("ide-plugins/jetbrains/build.gradle.kts", "utf8").match(/^version\s*=\s*"([^"]+)"/m) || [])[1]]
  ];
  const mismatches = checks.filter(([, v]) => v !== ver);
  if (mismatches.length > 0) {
    console.error("Version mismatch against " + ver + ":", mismatches);
    process.exit(1);
  }
  console.log("All 7 version manifests match " + ver);
' "$TAG_VER"
```

## Release Artifact & Provenance Verification

Every tagged release in `.github/workflows/release.yaml` publishes `SHA256SUMS.txt` and generates GitHub SLSA build provenance attestations for every file in `assets/*`.

```bash
# 1. Verify SHA-256 checksums for downloaded release assets
sha256sum -c SHA256SUMS.txt

# 2. Verify cryptographic SLSA build provenance with GitHub CLI
gh attestation verify clip-relay.exe --repo symudo/clip-relay
gh attestation verify clip-relay-webview.exe --repo symudo/clip-relay
gh attestation verify clip-relay-v1.2.2-windows-all-in-one.zip --repo symudo/clip-relay
```

## Release Workflow Security Guardrails

When modifying `.github/workflows/release.yaml`:

- Keep top-level `permissions: { contents: read }` so build jobs never receive write tokens.
- Restrict `contents: write`, `id-token: write`, and `attestations: write` strictly to the `publish` job.
- Pin every `uses:` action reference to an immutable 40-character commit SHA with an inline version comment (e.g., `# v7.0.1`).
- Keep workflow-level `concurrency` with `group: release-${{ github.ref }}` and `cancel-in-progress: false` so active releases are never partially canceled.
- Generate release notes dynamically with `gh release create --generate-notes` and avoid `sed`-based tag interpolation.
