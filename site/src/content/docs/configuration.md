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

The file is optional: `${XDG_CONFIG_HOME:-~/.config}/pinax/config.toml`, on Windows `%APPDATA%\pinax\config.toml`. It names the account per host or owner. A `<host>/<owner>` key wins over a `<host>` key:

```toml
[accounts]
"github.com/GravionLabs" = "GravionLabs"
"ghe.example.com" = "jdoe"
```

## Repository

`--repo [host/]owner/repo` names the repository; the host is github.com when left out. Without it pinax reads the remote `origin` of the current directory. For a GitHub Enterprise Server host, name the host: `--repo ghe.example.com/owner/repo`.

## Where the data is

The state directory of the mirror is `${XDG_STATE_HOME:-~/.local/state}/pinax`, on Windows `%LOCALAPPDATA%\pinax`:

- `<host>/<owner>/<repo>/store.db`: the copy of one repository, shared by all checkouts and worktrees. [`pinax status`](/commands#refresh-and-status) prints its path.
- `refresh/<UTC day>.tsv`: the [cost of the refreshes](/refresh#cost).

The [cache](/gh-wrapper#cache) and the [log](/gh-wrapper#log) of the gh wrapper are beside it.
