# AGENTS.md

Generated text (docs, issues, commits, code) is written in US English.

## Rules

- `crates/pinax-cli` stays a thin shell: logic goes into the library `crates/pinax`, which other tools embed.
- GitHub is the only source of truth; pinax never writes through its copy.
- No daemon, timer or background process.
- A token is never stored or logged, and a token of one host is never sent to another.
- A new dependency is at least 7 days old.
- One branch and one PR per PBI. Conventional commit messages.
- To add a rule to this file, do not edit it: write the rule under "Suggested AGENTS.md additions" in the pull request. A person decides.

## Verification

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo deny --all-features --locked check # needs cargo-deny installed
```

## Read before

- Before creating, titling or linking an issue, read `docs/agents-md-refs/issues.md`.
- Before changing the schema of the store (`MIGRATIONS` in `crates/pinax/src/store.rs`), read `docs/agents-md-refs/store-migrations.md`.
