---
title: MCP server
description: Serve the queries over the Model Context Protocol, with the setup per harness.
---

`pinax mcp [--repo [host/]owner/repo] [--account <name>]` speaks MCP over stdio, for harnesses without a shell step. The harness starts it and it ends when stdin closes. Without `--repo` it takes the repository of `origin` in the directory it is started in. One server answers for every mirrored repository: a call [names another one](#repositories) with `repo`.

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

Register a stdio server with the command `pinax` and the argument `mcp`. Add `--repo` when calls without `repo` should answer for a repository and the harness does not start it in a clone of it.

## Repositories

Every tool takes an optional `repo` (`[host/]owner/repo`). Without it the tool answers for the repository of the server, and its first call creates and fills the copy when there is none. A `repo` has to have a copy already: else the call is an error that names `pinax refresh --repo`, and nothing is created. A call takes `repo` or `owner`, not both. Without a host, `repo` and `owner` are on the host of the server's repository.

Started outside a clone and without `--repo`, the server has no repository of its own: each call names `repo` or `owner`, the host is github.com when left out, and a call with neither is an error.

## Tools

Besides these arguments each tool takes [`repo`](#repositories). Each argument has a `description` in its `inputSchema`, and the tool's description in `tools/list` names the `gh` command it replaces.

| Tool | Arguments | Answer |
| --- | --- | --- |
| `list` | `state` (`open`, `closed` or `all`; default `open`), `status`, `limit`, `labels` (array), `milestone`, `assignee`, `parent`, `updated_since`, `owner` (all optional; `parent` not with `owner`) | as the command with `--json` and the same options; `labels` is `--label` once per name |
| `ready` | `labeled_ready` (boolean, optional), `unassigned` (boolean, optional), `milestone` (optional), `owner` (optional), `sort` (`number` or `unblocks`, optional) | as the command with `--json` and the same options |
| `blocked` | `owner` (optional) | as the command with `--json` |
| `show`, `tree` | `nr` | as the command with `--json` |
| `milestone` | `title` (optional), `state` (`open`, `closed` or `all`; default `all`), `owner` (optional) | as the command with `--json` and the same options; all milestones by title without `title`; `state` with `title` fails |
| `graph` | `milestone`, `parent` (both optional) | [`graph`](https://github.com/GravionLabs/pinax/blob/main/schema/graph.schema.json): the dependencies that [`pinax graph`](/commands#graph) draws, as `{"as_of", "result": {"nodes", "edges"}}`, not as Mermaid text |
| `search` | `query` (plain words), `fts` (boolean, default `false`: `query` is FTS5 query syntax), `state` (`open`, `closed` or `all`; default `open`), `limit` (default 20), `owner` (optional) | as `pinax search <query>` with `--json` and the same options |
| `prs` | `state` (`open`, `closed`, `merged` or `all`; default `open`), `labels` (array), `base`, `head`, `author`, `draft` (boolean), `closes`, `limit`, `owner` (all optional; `closes` not with `owner`) | as `pinax prs` with `--json` and the same options; `labels` is `--label` once per name, `draft` `false` is `--draft=false` |
| `pr` | `nr` | as `pinax pr <nr>` with `--json` |
| `refresh` | `full` (optional) | as the command with `--json`, plus `as_of` |
| `status` | `owner` (optional) | as the command with `--json`, plus `as_of`; with `owner` as `status --owner --json`, without `as_of` |

With `owner` (a name on the [host of the server](#repositories)), `list`, `ready`, `blocked`, `milestone`, `search` and `prs` answer over every mirrored repository of the owner [as `--owner` does](/commands#across-repositories): `repo` per item and `failed`. `list` refuses `parent` together with `owner`, and `prs` refuses `closes` with it. `status` with `owner` answers over every copy of the owner as [`status --owner`](/commands#refresh-and-status) does: `{"owner", "copies", "failed"}`, without a request to GitHub, and an owner without a copy is an empty list, not an error.

Apart from `graph`, the [JSON shapes](/commands#json-output) are those of the command line. The queries refresh first when the copy is older than [`max-age`](/configuration#configuration-file), else 30 seconds. When GitHub [cannot be reached](/refresh#when-github-cannot-be-reached) or the quota is spent, they answer from the copy with `"stale": true`, which is no error; `refresh` fails then. A tool that fails says why in its result, marked as an error. No tool writes to GitHub.
