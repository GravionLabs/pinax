---
title: Report
description: Who uses the GitHub quota on one day.
---

```sh
pinax report [--day <YYYY-MM-DD>] [--json]   # default: today, UTC
```

The report reads two logs: the call log of the [gh wrapper](/gh-wrapper#log) and the cost log of the [refreshes](/refresh#cost) of the mirror. It asks GitHub nothing.

Per UTC hour it shows:

- the `gh` calls split into REST, GraphQL and other, and by cache result (`hit`, `miss`, `pass`, `mirror`)
- the calls per working directory and agent; a call without an agent names the process that ran it, as `(grandparent > parent)` (`(parent)` when the grandparent is not known), and `--json` carries `parent` and `grandparent` on such rows
- the calls per command or route
- the polls: the same call from the same directory more than once, with the shortest gap between two

The refreshes of the mirror, with their REST calls and GraphQL points, are a row of their own and not part of the calls.

`--json` follows [`schema/report.schema.json`](https://github.com/GravionLabs/pinax/blob/main/schema/report.schema.json).

Each run removes the files of both logs that are older than 14 days.
