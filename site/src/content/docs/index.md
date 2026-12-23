---
title: pinax
template: splash
head:
  - tag: title
    content: pinax
hero:
  image:
    html: |-
      <pre class="terminal" role="img" aria-label="A terminal with three commands. pinax ready lists two open issues that nothing blocks. pinax blocked lists one issue and the open issue that blocks it. pinax status shows that the last refresh cost 4 REST calls and no GraphQL point."><code><span class="prompt">$</span> <b>pinax ready</b>
      <i>#107</i>  open  [PBI] fix(search): plain words are searched
      <i>#108</i>  open  [PBI] feat(query): answer from the copy

      <span class="prompt">$</span> <b>pinax blocked</b>
      <i>#110</i>  [PBI] feat(cli): shell completions  &lt;- o/r#109 (open)

      <span class="prompt">$</span> <b>pinax status</b>
      repository: github.com/o/r
      age: 2 s
      last quota cost: REST calls 4, GraphQL points 0
      </code></pre>
  actions:
    - text: Get started
      link: /quick-start
      variant: primary
    - text: Install
      link: /install
      variant: secondary
    - text: Source on GitHub
      link: https://github.com/GravionLabs/pinax
      variant: minimal
vpHero:
  name: pinax
  text: GitHub issues, answered locally
  tagline: A read mirror for coding agents. Ask what is ready, what blocks what and what belongs to a milestone, without spending API quota on every question.
  backdrop: true
  frame: true
features:
  - title: Ready, blocked, tree
    details: Which issues can be started, what blocks the others and what belongs to a feature or a milestone, as text or JSON.
    link: /commands
  - title: MCP server
    details: The same queries as tools for an agent, over stdio.
    link: /mcp
  - title: gh wrapper
    details: Agents keep typing gh. The reads the copy can answer exactly never reach GitHub.
    link: /gh-wrapper
  - title: Quota report
    details: Who called GitHub, how often, and what the copy saved.
    link: /report
  - title: No daemon
    details: The copy refreshes when a question finds it too old. An unchanged repository costs no quota.
    link: /refresh
  - title: One-way
    details: GitHub stays the only source of truth. pinax never writes through its copy.
    link: /refresh
---

## Try it

```sh
pinax init          # makes the copy of the repository you are in
pinax ready         # the open issues that nothing blocks
pinax blocked       # the others, with what blocks them
```

[Install](/install) pinax, then follow the [quick start](/quick-start). The [commands](/commands) page has every query and option, and [configuration](/configuration) the settings.
