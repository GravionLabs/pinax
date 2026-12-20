---
title: Accounts and configuration
description: Which token pinax uses, the configuration file and the files pinax writes.
---

## Accounts

The token of a refresh comes from the first of these:

1. The account the caller names (`--account`).
2. The account of the configuration file.
3. `GH_TOKEN` or `GITHUB_TOKEN` for github.com, `GH_ENTERPRISE_TOKEN` for a GitHub Enterprise Server host.
4. The active `gh` account of the host.

The token of a named account is read with `gh auth token` on each run and never stored. An unknown account is an error; pinax does not fall back to another one. A token of one host is never sent to another.

The [gh wrapper](/gh-wrapper) does not use these rules: there `gh` chooses the account.

## Configuration file

The file is optional: `${XDG_CONFIG_HOME:-~/.config}/pinax/config.toml`, on Windows `%APPDATA%\pinax\config.toml`. It names the account per host or owner, where a `<host>/<owner>` key wins over a `<host>` key, and the default of `--max-age`:

```toml
max-age = 60

[accounts]
"github.com/GravionLabs" = "GravionLabs"
"ghe.example.com" = "jdoe"
```

`pinax config` reads and writes the file, so nobody has to edit it by hand:

```sh
pinax config list
pinax config set max-age 60
pinax config set accounts.github.com/GravionLabs GravionLabs
pinax config get max-age
pinax config unset max-age
pinax config path
```

The keys are `max-age` (seconds), `accounts.<host>` and `accounts.<host>/<owner>`. `set` creates the file when it is missing; `set` and `unset` keep the other entries and the comments. `set` asks `gh` whether it knows the account and writes only its name, never a token. An unknown key, an invalid value or an unknown account exits 1, and so does `get` of a key that is not set.

The age a query accepts is `--max-age`, else `max-age` of the file, else 30 seconds. This also applies to the queries of the [MCP server](/mcp).

## Repository

`--repo [host/]owner/repo` names the repository; the host is github.com when left out. Without it pinax reads the remote `origin` of the current directory. For a GitHub Enterprise Server host, name the host: `--repo ghe.example.com/owner/repo`.

## Where the data is

The state directory of the mirror is `${XDG_STATE_HOME:-~/.local/state}/pinax`, on Windows `%LOCALAPPDATA%\pinax`:

- `<host>/<owner>/<repo>/store.db`: the copy of one repository, shared by all checkouts and worktrees. [`pinax status`](/commands#refresh-and-status) prints its path.
- `refresh/<UTC day>.tsv`: the [cost of the refreshes](/refresh#cost).

The [cache](/gh-wrapper#cache) and the [log](/gh-wrapper#log) of the gh wrapper are beside it.
