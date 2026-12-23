---
title: MCP server
description: Serve the queries over the Model Context Protocol, with the setup per harness.
---

`pinax mcp [--repo [host/]owner/repo] [--account <name>]` speaks MCP over stdio, for harnesses without a shell step. The harness starts it and it ends when stdin closes. Without `--repo` it serves the repository of `origin` in the directory it is started in, and exits 2 when there is none. One server serves one repository.

## Setup

First [install pinax](/install), so that the harness finds `pinax` on its `PATH`. [`pinax init`](/commands#init) registers the server in Claude Code, Codex, Copilot CLI and OpenCode. It is optional for the command line, where queries sync by themselves. `pinax init --global` registers for the user instead of one project, see [Scope](/commands#scope). By hand:

### Claude Code

```sh
claude mcp add pinax -- pinax mcp                # this project only
claude mcp add --scope user pinax -- pinax mcp   # all projects
```

### Codex

In `~/.codex/config.toml`, which is for the user:

```toml
[mcp_servers.pinax]
command = "pinax"
args = ["mcp"]
```

### GitHub Copilot CLI

For the user:

```sh
copilot mcp add pinax -- pinax mcp
```

### OpenCode

In `opencode.json` of the project, or `~/.config/opencode/opencode.json` for the user:

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "pinax": { "type": "local", "command": ["pinax", "mcp"], "enabled": true }
  }
}
```

### Another harness

Register a stdio server with the command `pinax` and the argument `mcp`. Add `--repo` when the harness does not start it in a clone of the repository.

## Tools

| Tool | Arguments | Answer |
| --- | --- | --- |
| `list` | `state` (`open`, `closed` or `all`; default `open`), `limit`, `labels` (array), `milestone`, `assignee`, `parent`, `updated_since` (all optional) | as the command with `--json` and the same options; `labels` is `--label` once per name |
| `ready` | `labeled_ready` (boolean, optional), `milestone` (optional), `owner` (optional), `sort` (`number` or `unblocks`, optional) | as the command with `--json` and the same options |
| `blocked` | `owner` (optional) | as the command with `--json` |
| `show`, `tree` | `nr` | as the command with `--json` |
| `milestone` | `title` (optional), `owner` (optional) | as the command with `--json`; all milestones without `title` |
| `search` | `query` (plain words), `fts` (boolean, default `false`: `query` is FTS5 query syntax), `state` (`open`, `closed` or `all`; default `open`), `limit` (default 20) | as `pinax search <query>` with `--json` and the same options |
| `prs` | `state` (`open`, `closed`, `merged` or `all`; default `open`), `limit` (optional) | as `pinax prs` with `--json` and the same options |
| `refresh` | `full` (optional) | as the command with `--json`, plus `as_of` |
| `status` | | as the command with `--json`, plus `as_of` |

With `owner` (a name on the host of the server's repository), `ready`, `blocked` and `milestone` answer over every mirrored repository of the owner as `--owner` does: `repo` per issue and `failed`.

The [JSON shapes](/commands#json-output) are those of the command line. The queries refresh first when the copy is older than [`max-age`](/configuration#configuration-file), else 30 seconds. When GitHub [cannot be reached](/refresh#when-github-cannot-be-reached) or the quota is spent, they answer from the copy with `"stale": true`, which is no error; `refresh` fails then. A tool that fails says why in its result, marked as an error. No tool writes to GitHub.
