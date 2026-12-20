# pinax

A local read mirror of GitHub issues for coding agents.

Agents ask the same questions of GitHub over and over: which issues are ready, what blocks what, what belongs to a milestone. Each question costs API quota. pinax keeps a local copy of the issues of a repository and answers those questions from it, so most reads cost nothing.

- **One-way:** GitHub stays the only source of truth. pinax never writes through its copy; every write goes straight to GitHub.
- **No background process:** the mirror refreshes on demand when it is older than a few seconds. A check with an ETag costs no quota when nothing changed.
- **Fresh where it matters:** a read that decides a write (for example claiming an issue) reads GitHub live.
- **Interfaces:** a CLI with JSON output, an MCP server over stdio, and a Rust library that other tools (such as [poimen](https://github.com/GravionLabs/poimen)) embed.
- **gh wrapper:** an optional `gh` wrapper with an ETag cache and a call log, and a report of who uses the quota.

Status: early. The library stores and refreshes the mirror; the CLI and the MCP server are not there yet. See the issues and the milestones.

## Refresh

`Mirror::refresh` reads every issue once. Later runs ask two conditional REST requests (changed issues and issue events), which cost no quota when both answer `304`, and fetch only what changed with GraphQL. All issues are read again once a day, or on request; this removes deleted and transferred issues. A refresh younger than 30 seconds is skipped.

Each run appends its cost to `refresh/<UTC day>.tsv` in the state directory (`${XDG_STATE_HOME:-~/.local/state}/pinax`, Windows: `%LOCALAPPDATA%\pinax`): time, `host/owner/repo`, REST calls, GraphQL points.

## Accounts

The token of a refresh comes from the first of these:

1. The account the caller names (`--account`).
2. The account of the configuration file.
3. `GH_TOKEN` or `GITHUB_TOKEN` for github.com, `GH_ENTERPRISE_TOKEN` for a GitHub Enterprise Server host.
4. The active `gh` account of the host.

The configuration file is `${XDG_CONFIG_HOME:-~/.config}/pinax/config.toml` (Windows: `%APPDATA%\pinax\config.toml`). A `<host>/<owner>` key wins over a `<host>` key:

```toml
[accounts]
"github.com/GravionLabs" = "GravionLabs"
"ghe.example.com" = "jdoe"
```

The token of a named account is read with `gh auth token` on each run and never stored. An unknown account is an error; pinax does not fall back to another one.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
