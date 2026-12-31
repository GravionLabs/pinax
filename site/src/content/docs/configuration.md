---
title: Accounts and configuration
description: Which token pinax uses, the configuration file and the files pinax writes.
---

## Accounts

The token of a refresh comes from the first of these:

1. The account the caller names (`--account`).
2. `GH_TOKEN` or `GITHUB_TOKEN` for github.com, `GH_ENTERPRISE_TOKEN` for a GitHub Enterprise Server host.
3. The account of the configuration file.
4. The active `gh` account of the host.

The token of a named account is read with `gh auth token` on each run and never stored. An unknown account is an error; pinax does not fall back to another one. A token of one host is never sent to another.

For the calls of the [gh wrapper](/gh-wrapper) these rules do not apply: there `gh` chooses the account. A refresh the wrapper makes follows them, without a named account.

## Configuration file

The file is optional: `${XDG_CONFIG_HOME:-~/.config}/pinax/config.toml`, on Windows `%APPDATA%\pinax\config.toml`. It names the account per host or owner, where a `<host>/<owner>` key wins over a `<host>` key, the default of `--max-age`, the size of the [`ETag` cache](/gh-wrapper#cache) of the gh wrapper, and what [`ready`](#what-ready-lists) lists:

```toml
max-age = 60
cache-size = 512
ready-kinds = ["pbi", "bug", "task"]

[accounts]
"github.com/GravionLabs" = "GravionLabs"
"ghe.example.com" = "jdoe"
```

`pinax config` reads and writes the file, so nobody has to edit it by hand:

```sh
pinax config list
pinax config set max-age 60
pinax config set cache-size 512
pinax config set ready-kinds pbi,bug,task
pinax config set accounts.github.com/GravionLabs GravionLabs
pinax config get max-age
pinax config unset max-age
pinax config path
```

The keys are `max-age` (seconds), `cache-size` (the limit of the [`ETag` cache](/gh-wrapper#cache) in MiB, a whole number from 1 up, default 256; it is pruned at most once a minute, so it may be above the limit by what was stored in that minute), `project-status` (`true`, the default, or `false`: whether a refresh reads the [Project Status](/refresh#project-status), which needs a token with the scope `read:project`), `ready-kinds` and `hold-labels` (lists, see [What `ready` lists](#what-ready-lists)), `accounts.<host>` and `accounts.<host>/<owner>`. `set` creates the file when it is missing; `set` and `unset` keep the other entries and the comments. `set` asks `gh` whether it knows the account and writes only its name, never a token. An unknown key, an invalid value or an unknown account exits 1, and so does `get` of a key that is not set.

The age a query accepts is `--max-age`, else `max-age` of the file, else 30 seconds. This also applies to the queries of the [MCP server](/mcp).

### What `ready` lists

Two lists decide which open issues [`pinax ready`](/commands#ready) and the MCP tool `ready` list, in every repository. Upper and lower case do not matter.

| Key | Default | Meaning |
| --- | --- | --- |
| `ready-kinds` | `["pbi", "bug"]` | An issue counts when its title starts with `[<kind>]` or it has a label of that name. The empty list takes every open issue without an open sub-issue: a parent is done through its children. A sub-issue whose state pinax does not know counts as open. |
| `hold-labels` | `["needs-decision", "needs-refinement", "interactive", "release-test", "decision:*"]` | A label of that name holds an issue back. A `*` at the end matches any rest. The empty list holds nothing back. |

A list replaces the default, it does not add to it. On the command line the names are separated by commas, and an empty text is the empty list:

```sh
pinax config set hold-labels "wip,blocked:*"
pinax config set ready-kinds ""
pinax config unset ready-kinds   # the default again
```

A label with a comma in its name can only be written in the file. A value that is not a list of names makes `ready` exit 1.

## Network

### Certificates

pinax trusts the certificates the system trusts, as `gh` and the browser do, so a GitHub Enterprise Server with an internal CA or a proxy that inspects TLS works once its CA is in the trust store of the system:

- Windows: the certificate store of Windows, with the roots an administrator distributes.
- macOS: the keychains and their trust settings.
- Linux: the CA bundle of the distribution (for example `/etc/ssl/certs`), or the file `SSL_CERT_FILE` and the directories `SSL_CERT_DIR` name.

A certificate the system does not trust is refused, and pinax has no option to skip the check. pinax brings no list of its own and has no setting for an extra CA or a client certificate: add the CA to the system instead.

### Proxy

pinax reads the proxy from the environment. The first variable that is set and holds a valid URL applies to every request, whatever the scheme of the request:

1. `ALL_PROXY` or `all_proxy`
2. `HTTPS_PROXY` or `https_proxy`
3. `HTTP_PROXY` or `http_proxy`

The proxy is an `http://` or `https://` URL, or a bare `host:port`, which means `http://`; a user and password in the URL are sent to the proxy. SOCKS is not supported. `NO_PROXY` or `no_proxy` lists the hosts that go direct, separated by commas: an exact host or IP address (`localhost`, `127.0.0.1`), a suffix with a leading dot or `*.` (`.example.com`, `*.example.com`, which do not match `example.com` itself), or `*` for all hosts. The proxy settings of the system are not read.

The [gh wrapper](/gh-wrapper) leaves the network to `gh`, which has its own rules.

## Repository

`--repo [host/]owner/repo` names the repository; the host is github.com when left out. Without it pinax reads the remote `origin` of the current directory; only [`pinax remove`](/commands#remove-a-copy) requires it. For a GitHub Enterprise Server host, name the host: `--repo ghe.example.com/owner/repo`.

## Where the data is

The state directory of the mirror is `${XDG_STATE_HOME:-~/.local/state}/pinax`, on Windows `%LOCALAPPDATA%\pinax`:

- `<host>/<owner>/<repo>/store.db`: the copy of one repository, shared by all checkouts and worktrees. [`pinax status`](/commands#refresh-and-status) prints its path, [`pinax remove`](/commands#remove-a-copy) deletes it.
- `refresh/<UTC day>.tsv`: the [cost of the refreshes](/refresh#cost).
- `query/<UTC day>.tsv`: the [queries answered](/report#the-query-log), the `gh` calls the wrapper answered from the mirror too, without their arguments.
- `<host>/<owner>/<repo>/last-failure.json`: the time and reason of the [last failed refresh](/refresh#what-a-failed-refresh-leaves) of the copy, until one succeeds.
- `<host>/<owner>/<repo>/last-check`: the time of the last [daily check](/refresh#the-daily-check) for deleted and transferred issues and deleted comments.
- `rate-limit/<host>/<SHA-256 of the token>/<Unix time>`: an empty file per refused refresh, named after the time until which [no refresh with that token asks GitHub](/refresh#after-a-rate-limit-answer). The token itself is not stored.
- `outage/<host>/<Unix time>-<seconds>`: an empty file per failed connection or server error, named after the end and the length of [the pause of the host](/refresh#after-a-failed-connection). A successful refresh removes it.

The [cache](/gh-wrapper#cache) and the [log](/gh-wrapper#log) of the gh wrapper are beside it.
