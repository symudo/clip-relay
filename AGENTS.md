# ClipRelay Agent & Local Development Guide

## Locked Rust Builds & Tests

The `relay-app` Cargo workspace ships standalone binaries (`clip-relay` and `clip-relay-webview`) and commits `relay-app/Cargo.lock` for reproducible builds and stable CI caching. Always use `--locked` so local runs match CI and release workflows.

### Run Rust Workspace Tests (Locked)

```bash
cargo test --manifest-path relay-app/Cargo.toml --workspace --locked
```

Or via pnpm:

```bash
pnpm run test:rust
```

### Build Release Binaries (Locked)

```bash
cargo build --manifest-path relay-app/Cargo.toml --release --locked --bin clip-relay --bin clip-relay-webview
```

### Updating Rust Dependencies

When adding, modifying, or upgrading dependencies in `relay-app/Cargo.toml` or any workspace member `Cargo.toml`, refresh and commit `relay-app/Cargo.lock`:

```bash
cargo update --manifest-path relay-app/Cargo.toml
```

Then verify lockfile parity before committing:

```bash
cargo metadata --manifest-path relay-app/Cargo.toml --locked --format-version 1 > /dev/null
cargo test --manifest-path relay-app/Cargo.toml --workspace --locked
```

### Release Version Bumps

Bumping `workspace.package.version` in `relay-app/Cargo.toml` also changes workspace crate versions recorded in `relay-app/Cargo.lock`. Before pushing a `v*` release tag, regenerate `relay-app/Cargo.lock` (for example with `cargo update --workspace --manifest-path relay-app/Cargo.toml` or `cargo generate-lockfile --manifest-path relay-app/Cargo.toml`) and commit the updated lockfile so `--locked` release builds succeed.
