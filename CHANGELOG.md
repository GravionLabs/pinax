# Changelog

All notable changes to GravionLabs/pinax are documented here.
Versioning follows [Semantic Versioning](https://semver.org/).

---

## [0.27.1] — 2026-12-31

### Documentation
- Update CHANGELOG.md for v0.27.1 [skip ci]


## [0.27.0] — 2026-12-31

### Documentation
- **adr**: Amend ADR 0001 for a daily check and a weekly full resync (#329)
- Update CHANGELOG.md for v0.27.0 [skip ci]


### Features
- **sync**: A renamed label shows after the next refresh (#328)
- **sync**: A weekly full resync and a daily check for removed issues (#330)
- **sync**: The daily check finds deleted comments (#331)
- **report**: Refresh cost and mirror answers per repository (#332)
- **report**: Refreshes and their cost per trigger (#334)


## [0.26.0] — 2026-12-29

### Documentation
- Update CHANGELOG.md for v0.26.0 [skip ci]


### Features
- **query**: Ready carries assignees and update time, with --unassigned (#314)
- **query**: Prs filters by label, base, head, author, draft and closed issue (#313)
- **cli**: Pinax remove deletes the copy of a repository (#316)


## [0.25.0] — 2026-12-27

### Bug Fixes
- **wrapper**: A gh api read that GitHub refuses is asked once, not twice (#275)
- **sync**: Remove an issue GitHub no longer has from the copy (#279)
- **sync**: Name the new repository when a renamed one answers 301 (#281)
- **cli**: Search snippets and issue references read the same in every text output (#293)


### Documentation
- AGENTS.md is audited, and CI keeps it small (#307) (#309)
- Update CHANGELOG.md for v0.25.0 [skip ci]


### Features
- **cli**: Pinax status --owner lists every copy of an owner (#241)
- **wrapper**: Gh api --paginate of an answer with one page is a free conditional read (#242)
- **cli**: Pinax show and tree of a pull request say so (#280)
- **library**: The queries over an owner are in the library (#283)
- **wrapper**: Gh pr view --json mergeCommit is a free conditional read (#285)
- **wrapper**: Wrapper-status says when the Windows gh.exe copy is another build (#287)
- **cli**: Pinax refresh --owner brings every copy of an owner up to date (#294)
- **cli**: A first sync says on stderr what it does (#295)
- **wrapper**: The call log says what a pr view named that the copy lacks (#298)
- **report**: Show the writes that could not be marked stale (#292)
- **cli**: List, search and prs take --owner (#297)
- **cli**: Pinax milestone lists by title and takes --state (#300)
- **mcp**: List takes status, a graph tool, and every argument has a description (#299)
- **cli**: Pinax pr <n> and the MCP tool pr show one pull request (#302)


### Performance
- **wrapper**: Gh api rate_limit runs without the ETag cache (#276)
- **sync**: A full resync reads issues, pull requests and comments at the same time (#282)
- **cli**: A query over an owner refreshes its copies at the same time (#296)


### Refactoring
- **library**: Name the owner example of the library page `owner` (#304)


## [0.24.0] — 2026-12-25

### Documentation
- Update CHANGELOG.md for v0.24.0 [skip ci]


### Features
- **report**: The quota of the token as GitHub counts it, beside the local estimate (#238)


### Performance
- **sync**: A young copy with marked issues reads those alone, without the lists (#239)


## [0.23.0] — 2026-12-25

### Documentation
- **site**: Say what a schema change means for programs that embed pinax (#224)
- **adr**: Accept ADR 0002 on the Project Status (#225)
- **site**: The refresh page says that an ETag holds for one token (#234)
- Update CHANGELOG.md for v0.23.0 [skip ci]


### Features
- **sync**: After a failed connection the next refresh attempt comes after a growing pause (#221)
- **report**: The report names the repositories whose refresh failed (#222)
- **sync**: A due full resync waits while the remaining quota is below a reserve (#219)
- **mcp**: Every tool takes a repository, so one server answers for all copies (#223)
- **sync**: A failed refresh is recorded and pinax status shows it (#220)
- **wrapper**: The call log names the qualifiers of a --search that reached gh (#230)
- **wrapper**: Gh pr view with headRefOid or body is answered for a branch (#232)
- **sync**: The refresh log names the lists GitHub charged (#233)
- **wrapper**: The call log says why a gh api read was not answered from the cache (#228)


### Performance
- **sync**: The events and the changed issues are asked in pages of 30 (#227)
- **wrapper**: The ETag cache keeps its entries for the 7 days it promises (#231)
- **sync**: Changed issues, pull requests and blockers are read at the same time (#229)


## [0.22.0] — 2026-12-25

### Bug Fixes
- **store**: Leave no empty copy behind pinax status or a failed first refresh (#200)


### Documentation
- **site**: How pinax relates to poimen and partition, and the settled open points of ADR 0001 (#196)
- Update CHANGELOG.md for v0.22.0 [skip ci]


### Features
- **sync**: A moved watermark keeps the free check of the issue and comment lists (#197)
- **wrapper**: Gh issue view of an unchanged issue is a free conditional read on an old copy (#199)
- **sync**: After a rate-limit answer no refresh of the host asks before the reset time (#202)


## [0.21.1] — 2026-12-24

### Documentation
- Update CHANGELOG.md for v0.21.1 [skip ci]


### Refactoring
- **test**: One integration test binary per crate (#173)


## [0.21.0] — 2026-12-24

### Bug Fixes
- **report**: The quota counts free rate_limit calls and 304 answers (#163) (#167)
- **wrapper**: The logged reason names a field that is read live (#164) (#171)


### Documentation
- Update CHANGELOG.md for v0.21.0 [skip ci]


### Features
- **sync**: A refresh asks its independent requests at the same time (#165) (#169)
- **cli**: Pinax refresh --missing creates the copies the wrapper lacked (#166) (#170)


## [0.20.1] — 2026-12-23

### Bug Fixes
- **site**: An address with a trailing slash leads to its page (#159) (#160)
- **release**: The Homebrew formula has no redundant version (#158) (#161)


### Documentation
- Update CHANGELOG.md for v0.20.1 [skip ci]


## [0.20.0] — 2026-12-23

### Bug Fixes
- **search**: Plain words are searched, FTS5 syntax is an option (#107) (#147)


### Documentation
- Update CHANGELOG.md for v0.20.0 [skip ci]


### Features
- **config**: The kinds and hold labels of ready are settings (#114) (#150)
- **cli**: One command line with a help for every command (#109) (#152)
- **cli**: Shell completions (#110) (#153)
- **query**: List filters by label, milestone, assignee, parent and change time (#111) (#154)
- **query**: Ready ordered by what an issue unblocks (#112) (#155)
- **cli**: The dependencies of open issues as a Mermaid graph (#113) (#156)
- **query**: Answer from the copy when GitHub cannot be reached (#108) (#157)


## [0.19.0] — 2026-12-23

### Documentation
- **site**: Landing page with hero, feature cards and navigation (#117) (#141)
- **site**: How pinax works, with a diagram and examples (#118) (#142)
- **site**: Commands and gh wrapper pages that can be scanned (#119) (#143)
- Update CHANGELOG.md for v0.19.0 [skip ci]


### Features
- **wrapper**: Gh pr view with headRefOid or body is a free conditional read (#136) (#137)
- **wrapper**: Gh issue view with comments is a free conditional read (#139) (#140)


## [0.18.1] — 2026-12-22

### Bug Fixes
- **wrapper**: A merge of a new pull request and a comment edit keep the refresh incremental (#133) (#134)


### Documentation
- Update CHANGELOG.md for v0.18.1 [skip ci]


## [0.18.0] — 2026-12-22

### Bug Fixes
- **release**: Changelog without split commits, v0.15.1 notes corrected (#93) (#120)
- **wrapper**: A gh pr write marks its pull request and closing issues, not the whole repository (#91) (#121)
- **sync**: Concurrent refreshes of one store ask GitHub once (#103) (#131)


### Documentation
- Update CHANGELOG.md for v0.18.0 [skip ci]


### Features
- **wrapper**: Log the status of conditional reads that pass through (#92) (#123)
- **wrapper**: Gh repo view --json answered from the mirror (#94) (#124)
- **wrapper**: Log why a read was not answered from the mirror (#104) (#126)
- **report**: Reasons for passed reads and repositories without a mirror (#105) (#127)
- **sync**: Mirror the Project Status of issues (#75) (#128)
- **report**: Queries of the CLI and MCP and the balance of the mirror (#106) (#129)
- **query**: Show and filter the Project Status of issues (#89) (#130)


## [0.17.0] — 2026-12-22

### Documentation
- **adr**: ADR 0002 on mirroring the Project Status (#74) (#97)
- Update CHANGELOG.md for v0.17.0 [skip ci]


### Features
- **cli**: Ready, blocked and milestone across the repositories of an owner (#73) (#95)


## [0.16.0] — 2026-12-21

### Documentation
- Update CHANGELOG.md for v0.16.0 [skip ci]


## [0.15.1] — 2026-12-21

### Documentation
- **adr**: Accept ADR 0001
- Update CHANGELOG.md for v0.15.1 [skip ci]


### Features
- **report**: Name the process behind calls without an agent (#70) (#76)
- **wrapper**: Log the operation name of gh api graphql calls (#69) (#77)
- **sync**: Mirror the issue details gh prints for labels, milestone, author and assignees (#63) (#79)
- **wrapper**: Gh issue view --json answered from the mirror (#64) (#81)
- **report**: Estimated quota cost per resource and the calls saved (#71) (#82)
- **wrapper**: Gh issue list --json answered from the mirror (#65) (#83)
- **search**: Pinax search and the MCP tool search over FTS5 (#72) (#84)
- **sync**: Mirror the pull requests of a repository (#66) (#85)
- **cli**: Pinax prs, the MCP tool prs, and closing pull requests in show and ready (#67) (#86)
- **wrapper**: Gh pr view and gh pr list --json answered from the mirror (#68) (#87)


## [0.15.0] — 2026-12-20

### Documentation
- Update CHANGELOG.md for v0.15.0 [skip ci]


### Features
- **cli**: Pinax init --global and --harness, with Copilot


## [0.14.0] — 2026-12-20

### Documentation
- Update CHANGELOG.md for v0.14.0 [skip ci]


### Features
- **sync**: Mirror the milestones of a repository


## [0.13.1] — 2026-12-20

### Bug Fixes
- **wrapper**: Every issue write through gh marks the copy stale


### Documentation
- Update CHANGELOG.md for v0.13.1 [skip ci]


## [0.13.0] — 2026-12-20

### Documentation
- Update CHANGELOG.md for v0.13.0 [skip ci]


### Features
- **cli**: Pinax list and the MCP tool list


## [0.12.1] — 2026-12-20

### Documentation
- Update CHANGELOG.md for v0.12.1 [skip ci]


## [0.12.0] — 2026-12-20

### Bug Fixes
- **query**: Blockers in other repositories have their real state
- **auth**: A token variable wins over the configured account


### Documentation
- Update CHANGELOG.md for v0.12.0 [skip ci]


### Features
- **cli**: Pinax ready filters by label and milestone
- **sync**: Mirror the parent of each issue
- **query**: List issues with parent and blockers


## [0.11.1] — 2026-12-20

### Documentation
- **brand**: The tree icon as logo and favicon of pinax
- Update CHANGELOG.md for v0.11.1 [skip ci]


## [0.11.0] — 2026-12-20

### Documentation
- Update CHANGELOG.md for v0.11.0 [skip ci]


### Features
- **cli**: Add pinax init and pinax config


## [0.10.1] — 2026-12-20

### Documentation
- **site**: Add user documentation pages and shorten the README
- Update CHANGELOG.md for v0.10.1 [skip ci]


## [0.10.0] — 2026-12-20

### Documentation
- Update CHANGELOG.md for v0.10.0 [skip ci]


## [0.9.1] — 2026-12-20

### Bug Fixes
- **wrapper**: Read pr merge --squash and --rebase as flags without a value


### Documentation
- **site**: Add the GitHub Pages site and install instructions
- Update CHANGELOG.md for v0.9.1 [skip ci]


### Features
- **wrapper**: Writes through gh mark the affected issues stale


## [0.9.0] — 2026-12-20

### Documentation
- Update CHANGELOG.md for v0.9.0 [skip ci]


### Features
- **mcp**: Pinax mcp serves the queries over stdio


## [0.8.0] — 2026-12-20

### Documentation
- Update CHANGELOG.md for v0.8.0 [skip ci]


### Features
- **cli**: Pinax refresh, status and the queries with JSON output


## [0.7.0] — 2026-12-20

### Documentation
- Update CHANGELOG.md for v0.7.0 [skip ci]


### Features
- **sync**: Mirror all issue comments


## [0.6.0] — 2026-12-20

### Documentation
- Update CHANGELOG.md for v0.6.0 [skip ci]


### Features
- **report**: Pinax report shows who uses the quota


## [0.5.0] — 2026-12-20

### Documentation
- Update CHANGELOG.md for v0.5.0 [skip ci]


### Features
- **wrapper**: Gh wrapper with ETag cache and call log


## [0.4.0] — 2026-12-20

### Documentation
- Update CHANGELOG.md for v0.4.0 [skip ci]


### Features
- **query**: Ready, blocked, tree and milestone queries in the library


## [0.3.0] — 2026-12-20

### Documentation
- Update CHANGELOG.md for v0.3.0 [skip ci]


### Features
- **sync**: Incremental refresh with ETag checks and a daily full resync


## [0.2.0] — 2026-12-20

### Documentation
- Update CHANGELOG.md for v0.2.0 [skip ci]


### Features
- **store**: SQLite store per repository with a versioned schema


## [0.1.0] — 2026-12-20

### Bug Fixes
- **cli**: Satisfy clippy single_match_else


### Documentation
- README and dual license MIT OR Apache-2.0
- **adr**: Pinax is a one-way read mirror of GitHub issues
- Update CHANGELOG.md for v0.1.0 [skip ci]



