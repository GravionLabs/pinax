# pinax

A local read mirror of GitHub issues for coding agents.

Agents ask the same questions of GitHub over and over: which issues are ready, what blocks what, what belongs to a milestone. Each question costs API quota. pinax keeps a local copy of the issues of a repository and answers those questions from it, so most reads cost nothing.

- **One-way:** GitHub stays the only source of truth. pinax never writes through its copy; every write goes straight to GitHub.
- **No background process:** the mirror refreshes on demand when it is older than a few seconds. A check with an ETag costs no quota when nothing changed.
- **Fresh where it matters:** a read that decides a write (for example claiming an issue) reads GitHub live.
- **Interfaces:** a CLI with JSON output, an MCP server over stdio, and a Rust library that other tools (such as [poimen](https://github.com/GravionLabs/poimen)) embed.
- **gh wrapper:** an optional `gh` wrapper with an ETag cache and a call log, and a report of who uses the quota.

Status: planning. See the issues and the milestones.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
