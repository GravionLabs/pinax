# pinax

A local read mirror of GitHub issues for coding agents.

Agents ask the same questions of GitHub over and over: which issues are ready, what blocks what, what belongs to a milestone. Each question costs API quota. pinax keeps a local copy of the issues of a repository and answers those questions from it, so most reads cost nothing.

- **One-way:** GitHub stays the only source of truth. pinax never writes through its copy; every write goes straight to GitHub.
- **No background process:** the mirror refreshes on demand when it is older than a few seconds. A check with an ETag costs no quota when nothing changed.
- **Fresh where it matters:** a read that decides a write (for example claiming an issue) reads GitHub live.
- **Interfaces:** a CLI with JSON output, an MCP server over stdio, and a Rust library that other tools (such as [poimen](https://github.com/GravionLabs/poimen)) embed.
- **gh wrapper:** an optional `gh` wrapper with an ETag cache and a call log, and a report of who uses the quota.

Status: early. The library stores, refreshes and queries the mirror; the CLI has the queries, the MCP server, the `gh` wrapper and the report. See the issues and the milestones.

## Install

Download the archive for your system from the [latest release](https://github.com/GravionLabs/pinax/releases/latest) and put `pinax` on your `PATH`:

| System | Archive |
| --- | --- |
| Linux (x86_64) | `pinax-x86_64-unknown-linux-gnu.tar.gz` |
| macOS (Apple silicon) | `pinax-aarch64-apple-darwin.tar.gz` |
| macOS (Intel) | `pinax-x86_64-apple-darwin.tar.gz` |
| Windows (x86_64) | `pinax-x86_64-pc-windows-msvc.zip` |

Each archive has a `.sha256` file to check the download.

From source, with a Rust toolchain:

```sh
cargo install --git https://github.com/GravionLabs/pinax --locked pinax-cli
```

pinax reads GitHub with the token of the [GitHub CLI](https://cli.github.com) `gh` or of `GH_TOKEN`, see [Accounts](#accounts).

## Commands

```sh
pinax ready                  # open PBIs and Bugs that nothing holds back
pinax blocked                # open issues with an open or unknown blocker
pinax show <nr>              # one issue: title, state, labels, milestone, assignees,
                             # author, timestamps, body, links, comments (oldest first)
pinax tree <nr>              # an issue and its sub-issues
pinax milestone <title>      # the issues of a milestone: title, M<n> or version
pinax refresh [--full]       # bring the copy up to date now; --full reads everything
pinax status                 # store path, age, last full resync, last quota cost
pinax mcp                    # serve the queries over MCP on stdio
pinax --version              # pinax <version>
```

| Option | Commands | Meaning |
| --- | --- | --- |
| `--repo [host/]owner/repo` | all but `--version` | The repository; the host is github.com when left out. Default: the git remote `origin` of the current directory. |
| `--account <name>` | queries, `refresh`, `mcp` | The `gh` account, see [Accounts](#accounts). |
| `--max-age <s>` | queries | Refresh first when the copy is older (default 30). The `X-Poll-Interval` of GitHub, when longer, wins. |
| `--json` | all but `--version` and `mcp` | One JSON object instead of the short table. |

The queries are `ready`, `blocked`, `show`, `tree` and `milestone`. A query whose refresh fails answers nothing and exits 1. `refresh` always asks GitHub.

Each `--json` object follows [`schema/<command>.schema.json`](schema). Those of the queries are `{"as_of": …, "result": …}`.

Exit codes: 0 ok; 1 error, with a message on stderr (also an unknown issue or milestone); 2 usage (also no `--repo` outside a repository with an `origin`).

The `gh` wrapper and the report have their own commands below.

## MCP server

`pinax mcp [--repo [host/]owner/repo] [--account <name>]` speaks MCP over stdio, for harnesses without a shell step. The harness starts it and it ends when stdin closes. Without `--repo` it serves the repository of `origin` in the directory it is started in, and exits 2 when there is none.

| Tool | Arguments | Answer |
| --- | --- | --- |
| `ready`, `blocked` | | as the command with `--json` |
| `show`, `tree` | `nr` | as the command with `--json` |
| `milestone` | `title` | as the command with `--json` |
| `refresh` | `full` (optional) | as the command with `--json`, plus `as_of` |
| `status` | | as the command with `--json`, plus `as_of` |

The queries refresh first when the copy is older than 30 seconds. No tool writes to GitHub.

Claude Code:

```sh
claude mcp add pinax -- pinax mcp
```

Codex, in `~/.codex/config.toml`:

```toml
[mcp_servers.pinax]
command = "pinax"
args = ["mcp"]
```

OpenCode, in `opencode.json`:

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "pinax": { "type": "local", "command": ["pinax", "mcp"], "enabled": true }
  }
}
```

## gh wrapper

`pinax gh <argument>…` runs a `gh` call and writes one log line for it. A plain REST read is revalidated with an `ETag` cache, so an unchanged answer (`304`) costs no quota; every other call runs unchanged. `gh` chooses the account: the `[accounts]` of the mirror do not apply.

```sh
pinax setup-wrapper [--dir <dir>]   # places a gh in <dir>
pinax wrapper-status [--dir <dir>]
pinax remove-wrapper [--dir <dir>]
```

- macOS and Linux: `<dir>` is `~/.local/bin`; the `gh` there is a `sh` script that calls this `pinax` (run `setup-wrapper` again when the binary moves).
- Windows: `<dir>` is `%LOCALAPPDATA%\pinax\bin`; the `gh.exe` there is a copy of the binary (run `setup-wrapper` again after an update).
- `setup-wrapper` overwrites only its own file and the wrapper of the `github-quota` skill, which it replaces. It changes no shell profile or `PATH` setting: when `<dir>` is not before the real `gh`, it prints what to do.
- Cached: `gh api <route>` with `GET`, at most the flags `-X GET`, `-H`, `--jq` and `--silent`, no own `If-*` header and no `{placeholder}`, with a stdout that is not a terminal. `--jq` needs `jq` on `PATH`. Anything else, and any error, runs the real `gh`. `GITHUB_QUOTA_CACHE=off` turns the cache off.
- Entries are in `${XDG_STATE_HOME:-~/.local/state}/gh-cache`: mode 0600, never the token, unused for 7 days or beyond 64 MiB they go on the next store.
- The log is `${XDG_STATE_HOME:-~/.local/state}/gh-calls/<UTC day>.tsv`, on Windows below the user directory too: time, parent, grandparent, working directory, `DELIVER_RUN`, agent, kind of token, method, call, cache (`hit`, `miss` or `pass`). It holds no token, header or field value. On Windows the two process names are `-`. `setup-wrapper` removes files older than 14 days.

## Report

```sh
pinax report [--day <YYYY-MM-DD>] [--json]   # default: today, UTC
```

Who uses the quota on one day: per UTC hour the calls split into REST, GraphQL and other and by cache result (`hit`, `miss`, `pass`), per working directory and agent, per call, and the polls (the same call from the same directory, with the shortest gap between two). The refreshes of the mirror, with their REST calls and GraphQL points, are a row of their own and not part of the calls. `--json` follows [`schema/report.schema.json`](schema/report.schema.json). Each run removes the files of both logs that are older than 14 days.

## Queries

The [commands](#commands) refresh first; the library answers from the store alone. Each answer has `as_of`, the time of the last refresh of the oldest store it read (`null`: never refreshed).

- `Mirror::ready`: open PBIs and Bugs without a hold label (`needs-decision`, `needs-refinement`, `interactive`, `release-test`, `decision:*`) and without a blocker that holds, optionally with the label `ready` and of one milestone (with the work below its open Features). A blocker holds until it is closed as completed. The ready mark and `Requires:` lines are not checked.
- `Mirror::blocked`: open issues with their open blockers, as `owner/repo#n`.
- `Mirror::tree`: an issue and its sub-issues with state and level.
- `Mirror::milestone`: the issues of a milestone, found by its title, `M<n>` or version.
- `Mirror::show`: one issue with its links and comments.

`Mirror::status` reports the store path, age, last full resync and last quota cost.

A blocker or sub-issue in another repository of the same owner is looked up in the store of that repository. Without one it is unknown, and an unknown blocker counts as open.

## Refresh

`Mirror::refresh` reads every issue and every issue comment once. Later runs ask three conditional REST requests (changed issues, issue events and changed comments), which cost no quota when all answer `304`, and fetch only the changed issues with GraphQL. Comments of pull requests are not mirrored; `Mirror::comments` returns those of an issue, oldest first. All issues and comments are read again once a day, or on request; this removes deleted and transferred issues and deleted comments. A refresh younger than 30 seconds is skipped.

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
