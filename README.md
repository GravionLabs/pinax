# pinax

<img src="site/public/favicon.svg" width="96" alt="pinax logo">

A local read mirror of GitHub issues for coding agents.

Agents ask the same questions of GitHub over and over: which issues are ready, what blocks what, what belongs to a milestone. Each question costs API quota. pinax keeps a local copy of the issues of a repository and answers those questions from it, so most reads cost nothing. Whether a blocker in another repository is open or closed comes from GitHub too: a [refresh](https://gravionlabs.github.io/pinax/refresh#blockers-in-other-repositories) reads it and keeps it in that copy.

- **One-way:** GitHub stays the only source of truth. pinax never writes through its copy; every write goes straight to GitHub.
- **No background process:** the mirror refreshes on demand when it is older than a few seconds. A check with an ETag costs no quota when nothing changed.
- **Fresh where it matters:** a read that decides a write (for example claiming an issue) reads GitHub live.
- **Interfaces:** a CLI with JSON output, an MCP server over stdio, and a Rust library that other tools (such as [poimen](https://github.com/GravionLabs/poimen)) embed.
- **gh wrapper:** an optional `gh` wrapper with an ETag cache and a call log, and a report of who uses the quota.

Status: early. See the issues and the milestones.

## Install

With [Homebrew](https://brew.sh), on macOS and Linux:

```sh
brew install gravionlabs/tap/pinax
```

Or download an archive from the [latest release](https://github.com/GravionLabs/pinax/releases/latest), let [cargo-binstall](https://github.com/cargo-bins/cargo-binstall) do that:

```sh
cargo binstall --git https://github.com/GravionLabs/pinax pinax-cli
```

Or build from source:

```sh
cargo install --git https://github.com/GravionLabs/pinax --locked pinax-cli
```

## Example

In a clone of a repository, signed in with the [GitHub CLI](https://cli.github.com):

```sh
pinax init            # optional: first sync; offers the gh wrapper and the MCP server
pinax list            # all open issues, most recently updated first
pinax ready           # open PBIs and Bugs that nothing holds back
pinax show 12 --json  # one issue as JSON
pinax config set max-age 60  # settings, without editing config.toml
```

`pinax init` is optional: queries sync by themselves. The `gh` wrapper it offers is installed once per machine. It registers the MCP server in Claude Code, Codex, GitHub Copilot CLI and OpenCode (`--harness` names some of them). In Claude Code the server is for the project `init` ran in; `pinax init --global` registers it for the user, in all projects. Codex and Copilot CLI always use the user configuration. Details: [scope](https://gravionlabs.github.io/pinax/commands#scope).

## Accounts

The token of a refresh comes from the first of these: `--account`, the token variable of the host (`GH_TOKEN` or `GITHUB_TOKEN` for github.com, `GH_ENTERPRISE_TOKEN` for a GitHub Enterprise Server host), the account of the [configuration file](https://gravionlabs.github.io/pinax/configuration), the active `gh` account.

## Documentation

The [documentation](https://gravionlabs.github.io/pinax/) has the rest:

- [Install](https://gravionlabs.github.io/pinax/install) and [quick start](https://gravionlabs.github.io/pinax/quick-start)
- [Commands and JSON output](https://gravionlabs.github.io/pinax/commands)
- [MCP server](https://gravionlabs.github.io/pinax/mcp)
- [gh wrapper](https://gravionlabs.github.io/pinax/gh-wrapper) and [report](https://gravionlabs.github.io/pinax/report)
- [Accounts and configuration](https://gravionlabs.github.io/pinax/configuration)
- [Refresh and freshness](https://gravionlabs.github.io/pinax/refresh)
- [Rust library](https://gravionlabs.github.io/pinax/library)

## Development

[AGENTS.md](AGENTS.md) has the rules and the commands that verify a change.

CI tests a pull request on Linux. macOS and Windows run too when the changed code differs per system, or when a `Cargo.toml`, the lockfile, the toolchain or `ci.yml` changed; a change of documents runs no Rust job. After the merge and for a release all three run. A push to `release/next` does not cancel a running run; of the waiting ones only the newest is kept, and it covers the commits between. A rerun of an older run displaces that waiting run. The label `ci:all-systems` runs all three once, for the present head of a pull request; to repeat it after a push, remove it and set it again.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
