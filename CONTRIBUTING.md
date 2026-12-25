# Contributing to Perihelion

Thank you for your interest in contributing to **Perihelion**!

## Development Setup

See [platform support](README.md#platform-support) before trying a non-macOS source build. The tested packaging path is the macOS bundle.

1. Ensure you have the Rust toolchain specified in [`rust-toolchain.toml`](rust-toolchain.toml).
2. Clone the repository and run the workspace test suite:

```bash
cargo test --workspace
```

3. Run the desktop app in development mode:

```bash
cargo run --bin perihelion
```

## Workspace Guidelines

- Keep `perihelion-engine` and lower crates (`perihelion-core`, `perihelion-acp`, `perihelion-git`, `perihelion-store`, `perihelion-handoff`, `perihelion-memory`, `perihelion-terminal`) strictly UI-independent.
- Never block the GPUI UI thread with disk walks, git operations, or external CLI invocations—use `cx.background_spawn` with revision guards.
- Never force-push or destructively discard uncommitted work without explicit user confirmation.
- Write unit or integration tests for every behavioral change.

## Before Opening a Pull Request

Make sure all checks pass cleanly:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Keep pull requests small, focused, and well-described.
