---
name: rs-test
description: 'Write and run Rust tests: unit and tests/ integration, cargo test, mockall, proptest. Use when writing or running tests in a Rust project.'
---

## Prerequisites

- Rust toolchain via rustup, `Cargo.toml` at the project root
- Optional: `cargo install cargo-nextest`

## Test Runner

Defaults below; override: `implementation`.

- **Run all**: with a `.config/nextest.toml` `cargo nextest run --all-features`, then `cargo test --doc` (nextest runs no doctests); without one `cargo test --all-features`
- **Targeted run** (per commit): `cargo test <name>` for the changed module or `cargo test --test it <module>::`; unknown mapping: `cargo test --lib`

### Layout and Naming

- Unit tests in `#[cfg(test)] mod tests` of the same file; integration tests in `tests/`, public API only
- One integration test binary per crate: `tests/it/main.rs` declares one `mod` per topic, shared helpers are `mod`s there. Every `tests/*.rs` file is a binary of its own that links the whole crate: slow builds, large `target/`
- A new file directly under `tests/` only when the test needs that binary to itself (`harness = false`, a custom `main`), with the reason in its first comment
- Name tests `<condition>_<expected>` (for example `empty_input_returns_error`)

## Writing Tests

- Where possible assert on `Result` values, not on panics; cover each error variant
- `mockall` only for trait boundaries you own, never internals; `proptest` for parsers, serializers and invariants over many inputs
- Only when `detect-techstack` reports `frameworks: ["tauri"]`: keep command logic in pure functions and test those; `tauri::test` (mock runtime) is optional for the command wiring; delegate the frontend to `ts-test`

## Stable test processes

- A process a test starts inherits no variable of the tool under test (`env_remove` each, in one shared helper): a test run from inside the running tool must not reach the live instance. Point `HOME` and config paths at a temp directory
- Wait for a condition with a deadline, never a fixed `sleep`
- Bind port 0; keep Unix socket paths short (`sun_path` holds about 100 bytes)
- Every process, terminal and server a test starts ends with the test, also when it fails (`Drop` guard)
- A test that re-runs its own binary passes the full test path with the module prefix to `--exact`
- Tests that start servers or terminals: a nextest test group with a small `max-threads`, and a `slow-timeout` that terminates a hanging test. A retry reports flaky, it does not hide it

## Gotchas

- Tests run in parallel: no shared mutable state or fixed file paths; use `tempfile`
- A `mockall` async trait needs `#[async_trait]` above `#[automock]` (attribute order matters)
- `proptest` stores failing cases in `proptest-regressions/`: commit that directory
- `#[ignore]` needs a reason string and a run command in a comment

## Review rules

Bar for a new test: `implementation` `references/test-quality.md`; catalog: `code-review` `references/test-antipatterns.md`. Forms here:

- 🔴 A spawned process that keeps the environment variables of the tool under test
- 🟡 A new `tests/*.rs` file where a module in `tests/it/` would do
- 🔴 A lone `assert!(r.is_ok())`
- 🔴 `#[should_panic]` without `expected`
- 🔴 Only `mockall` `times()` expectations
- 🟡 A test of a private `fn` (reached by `use super::*`) when the `pub` one covers it
