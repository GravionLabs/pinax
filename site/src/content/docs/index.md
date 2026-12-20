---
title: pinax
template: splash
vpHero:
  name: pinax
  tagline: A local read mirror of GitHub issues for coding agents.
hero:
  actions:
    - text: Get started
      link: /install
---

Agents ask GitHub the same questions again and again: which issues are ready, what blocks what, what belongs to a milestone. Each one costs API quota. pinax keeps a local, one-way copy of the issues of a repository and answers from it.

- **CLI** with JSON output, and an **MCP server** over stdio.
- **No background process:** the copy refreshes on demand, and an unchanged repository costs no quota.
- An optional **`gh` wrapper** with an ETag cache, and a report of who uses the quota.
