# Contributing to Tempa

Thank you for your interest in contributing to **Tempa**!

## Development Setup

See [platform support](README.md#platform-support) before trying a non-macOS source build. The tested packaging path is the macOS bundle.

1. Ensure you have the Rust toolchain specified in [`rust-toolchain.toml`](rust-toolchain.toml).
2. Clone the repository and run the workspace test suite:

```bash
cargo test --workspace
```

3. Run the desktop app in development mode:

```bash
cargo run --bin tempa
```

## Workspace Guidelines

- Keep `tempa-engine` and lower crates (`tempa-core`, `tempa-acp`, `tempa-git`, `tempa-store`, `tempa-handoff`, `tempa-memory`, `tempa-terminal`) strictly UI-independent.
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
