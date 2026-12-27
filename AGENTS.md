# AGENTS.md

Guidance for humans and coding agents working in this repository. Generated text (docs, issues, commits, code) is written in US English.

## Architecture

- `crates/pinax`: the library (store, sync, queries). Other tools embed it.
- `crates/pinax-cli`: the binary `pinax`, a thin shell over the library.
- Decisions: `docs/adr/`. GitHub is the only source of truth; pinax never writes through its copy.
- Supported systems: Linux, macOS and Windows.

## Rules

- No daemon, timer or background process.
- A token is never stored or logged, and a token of one host is never sent to another.
- A new dependency is at least 7 days old.

## Verification

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

CI runs them for a pull request on Linux, and on macOS and Windows only when the changed code differs per system or a `Cargo.toml`, the lockfile, the toolchain or `ci.yml` changed; only documents: not at all. After the merge and for a release all three run. When in doubt, set the label `ci:all-systems` on the pull request: it runs all three once, for the present head.

## Issue and PR conventions

- Hierarchy: Epic → Feature → PBI, linked as native sub-issues; dependencies as "blocked by". Titles carry the level prefix (`[PBI] feat(scope): …`).
- One branch and one PR per PBI; the PR body says `Closes #<PBI>`. Conventional commit messages.
- A change with a new migration of the store (`MIGRATIONS` in `crates/pinax/src/store.rs`) is a breaking change: every older pinax on the machine refuses a migrated store. Mark it with `!` in the commit and the pull request title (`feat(store)!: …`), so that the changelog of the release names it; `cliff.toml` leaves out `chore`, `ci`, `style`, `test` and `build`, so use another type.
