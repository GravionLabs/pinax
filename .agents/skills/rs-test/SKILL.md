---
name: rs-test
description: 'Write and run Rust tests: unit and tests/ integration, cargo test, mockall, proptest. Use when writing or running tests in a Rust project.'
---

## Prerequisites

- Rust toolchain via rustup, `Cargo.toml` at the project root
- Optional: `cargo install cargo-nextest`

## Test Runner

Defaults below; override: `implementation`.

- **Run all**: `cargo test --all-features`
- **Targeted run** (per commit): `cargo test <name>` for the changed module or `cargo test --test <file>`; unknown mapping: `cargo test --lib`
- **Faster runner (optional)**: `cargo nextest run` (does not run doctests; also run `cargo test --doc`)

### Layout and Naming

- Unit tests in `#[cfg(test)] mod tests` of the same file; integration tests in `tests/*.rs`, public API only
- Shared helpers in `tests/common/mod.rs`
- Name tests `<condition>_<expected>` (for example `empty_input_returns_error`)

## Writing Tests

- Where possible assert on `Result` values, not on panics; cover each error variant
- `mockall` only for trait boundaries you own, never internals; `proptest` for parsers, serializers and invariants over many inputs
- Only when `detect-techstack` reports `frameworks: ["tauri"]`: keep command logic in pure functions and test those; `tauri::test` (mock runtime) is optional for the command wiring; delegate the frontend to `ts-test`

## Gotchas

- Tests run in parallel: no shared mutable state or fixed file paths; use `tempfile`
- A `mockall` async trait needs `#[async_trait]` above `#[automock]` (attribute order matters)
- `proptest` stores failing cases in `proptest-regressions/`: commit that directory
- `#[ignore]` needs a reason string and a run command in a comment

## Review rules

Bar for a new test: `implementation` `references/test-quality.md`; catalog: `code-review` `references/test-antipatterns.md`. Forms here:

- 🔴 A lone `assert!(r.is_ok())`
- 🔴 `#[should_panic]` without `expected`
- 🔴 Only `mockall` `times()` expectations
- 🟡 A test of a private `fn` (reached by `use super::*`) when the `pub` one covers it
