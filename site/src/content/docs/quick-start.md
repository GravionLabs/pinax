---
title: Quick start
description: The first queries against a repository.
---

[Install pinax](/install) and sign in with `gh auth login` (or set `GH_TOKEN`). Then, in a clone of a repository:

```sh
pinax init           # optional: first sync; offers the gh wrapper and the MCP server
pinax ready          # open PBIs and Bugs that nothing holds back
pinax show 12        # one issue with its links and comments
pinax status         # where the copy is, how old it is, what it cost
```

`init` is optional, since a query syncs by itself. The MCP server it registers in Claude Code is for this project only; `pinax init --global` registers it for all projects, see [Scope](/commands#scope). The gh wrapper is installed once per machine.

Outside a clone, name the repository:

```sh
pinax ready --repo GravionLabs/pinax
```

The first query reads all issues and comments of the repository. Later ones ask GitHub only what changed, see [Refresh and freshness](/refresh).

## Which issues are "ready"

An open issue is listed by `ready` when all of this is true:

- It is a PBI or a Bug: its title starts with `[PBI]` or `[Bug]`, or it has a label `pbi` or `bug`.
- It has none of the hold labels `needs-decision`, `needs-refinement`, `interactive`, `release-test` or `decision:<type>`.
- Every issue that blocks it is closed as completed.

The kinds and the hold labels are settings: see [What `ready` lists](/configuration#what-ready-lists).

## Next steps

- [Commands and JSON output](/commands)
- [MCP server](/mcp), so that an agent asks pinax instead of GitHub
- [gh wrapper](/gh-wrapper) and [report](/report), to save quota and see who uses it
