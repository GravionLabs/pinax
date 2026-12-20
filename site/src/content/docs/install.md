---
title: Install
description: Release archives, a build from source and what pinax needs to run.
---

pinax runs on Linux, macOS and Windows.

## Release archive

Download the archive for your system from the [latest release](https://github.com/GravionLabs/pinax/releases/latest) and put `pinax` on your `PATH`:

| System | Archive |
| --- | --- |
| Linux (x86_64) | `pinax-x86_64-unknown-linux-gnu.tar.gz` |
| macOS (Apple silicon) | `pinax-aarch64-apple-darwin.tar.gz` |
| macOS (Intel) | `pinax-x86_64-apple-darwin.tar.gz` |
| Windows (x86_64) | `pinax-x86_64-pc-windows-msvc.zip` |

Each archive has a `.sha256` file to check the download.

## From source

With a Rust toolchain:

```sh
cargo install --git https://github.com/GravionLabs/pinax --locked pinax-cli
```

## Check the installation

```sh
pinax --version
```

## What pinax needs

- A token for GitHub. The one of the [GitHub CLI](https://cli.github.com) `gh` or of `GH_TOKEN` will do, see [Accounts](/configuration#accounts).
- `git`, when you leave out `--repo`: pinax then reads the remote `origin` of the current directory.
- For the [gh wrapper](/gh-wrapper): `gh`, and `jq` for cached calls with `--jq`.

Next: [Quick start](/quick-start).
