---
title: Install
description: Homebrew, release archives, cargo binstall, a build from source and what pinax needs to run.
---

pinax runs on Linux, macOS and Windows.

## Homebrew

On macOS and Linux:

```sh
brew install gravionlabs/tap/pinax
```

This installs the binary of the latest release and its [completions](/commands#completions) for bash, zsh and fish. Your shell loads them when it is set up for [Homebrew's completions](https://docs.brew.sh/Shell-Completion). `pinax init` is not run, see [Set up](#set-up).

## Release archive

Download the archive for your system from the [latest release](https://github.com/GravionLabs/pinax/releases/latest) and put `pinax` on your `PATH`:

| System | Archive |
| --- | --- |
| Linux (x86_64) | `pinax-x86_64-unknown-linux-gnu.tar.gz` |
| Linux (arm64) | `pinax-aarch64-unknown-linux-gnu.tar.gz` |
| macOS (Apple silicon) | `pinax-aarch64-apple-darwin.tar.gz` |
| macOS (Intel) | `pinax-x86_64-apple-darwin.tar.gz` |
| Windows (x86_64) | `pinax-x86_64-pc-windows-msvc.zip` |

Each archive has a `.sha256` file to check the download.

## cargo binstall

With [cargo-binstall](https://github.com/cargo-bins/cargo-binstall), which downloads the release archive for your system instead of building:

```sh
cargo binstall --git https://github.com/GravionLabs/pinax pinax-cli
```

Keep `--git`: pinax is not published on crates.io. The systems are those of the table above.

## From source

With a Rust toolchain of version 1.100.1 or newer:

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

## Set up

Nothing else is needed: queries sync by themselves. [`pinax init`](/commands#init) is optional and offers two things. The [gh wrapper](/gh-wrapper) is installed once per machine. The [MCP server](/mcp) is registered per [scope](/commands#scope): in Claude Code for one project, or with `pinax init --global` for the user.

Next: [Quick start](/quick-start).
