# Migrations of the store

A change with a new migration of the store (`MIGRATIONS` in `crates/pinax/src/store.rs`) is a breaking change: every older pinax on the machine refuses a migrated store.

Mark it with `!` in the commit and the pull request title (`feat(store)!: …`), so that the changelog of the release names it. `cliff.toml` leaves out `chore`, `ci`, `style`, `test` and `build`, so use another type.
