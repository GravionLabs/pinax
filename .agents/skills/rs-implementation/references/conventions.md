# Rust conventions

## Module layout

- Binary crate: `src/main.rs` thin, logic in `src/lib.rs` so it is testable
- Re-export the public API from `lib.rs`; keep everything else `pub(crate)`
- Workspaces: shared dependency versions in `[workspace.dependencies]`

## Errors

- Library: one `thiserror` enum per module or crate; never return `Box<dyn Error>` from a library API
- Binary/app boundary: `anyhow::Result` with `.context("what failed")`

## unsafe

- Keep the block minimal, wrap it in a safe function and document the invariant with `// SAFETY:`
- Add `#![forbid(unsafe_code)]` to crates that need none

## async (tokio)

- `#[tokio::main]` only in binaries; libraries expose `async fn` and stay runtime-agnostic where possible
- Never block in async code: use `tokio::fs`, `tokio::time::sleep`, or `tokio::task::spawn_blocking`
- Do not hold a `std::sync::Mutex` guard across `.await`
- Spawned tasks need an owner: keep the `JoinHandle` or use a `JoinSet`
