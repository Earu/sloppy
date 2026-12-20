# sloppy

A record of everything set up on your machines (services, configs, scripts), kept in a git repo of your own: one folder per entry, each with a `manifest.toml` and a `README.md`. `sloppy` installs, removes and runs the entries, and reports whether each one is installed and still matches the repo.

The binary holds no entries. It reads a local clone of your repo, or fetches it with git into `~/.cache/sloppy/repos/` and falls back to that copy when offline.

## Dependencies

- `git`. Fetching a private repo needs git credentials for it (an ssh key, or `gh auth setup-git` for GitHub).
- `curl` for `self-update` only.
- Building: Rust. Release builds also need `zig` and `cargo-zigbuild`.

## Install

```sh
cargo install --path .
```

Release assets: `sloppy-x86_64-linux`, `sloppy-aarch64-linux`, `sloppy-aarch64-macos`. Update with `sloppy self-update`.

## Set up

```sh
sloppy init ~/sloppy                      # new repo in ~/sloppy
sloppy init ~/sloppy --url <git url>      # clone an existing repo (or an empty one) into ~/sloppy
sloppy init ~/existing-clone              # use a clone you already have
sloppy init --url <git url>               # no clone: fetch the repo, for headless machines
```

A repo is any folder with a `sloppy.toml` at its root. `init` writes `~/.config/sloppy/config.toml`:

```toml
repo = "~/sloppy"          # local clone
remote = "<git url>"       # fetched when there is no local clone
ref = "main"               # branch, tag or full commit id
auto_push = false          # sloppy save also pushes
update_url = "<url>"       # where self-update downloads from
```

`sloppy self-update` downloads `<update_url>/sloppy-<arch>-<os>` with curl and replaces itself when the download reports another version. The default is `https://github.com/Earu/sloppy/releases/latest/download`; `SLOPPY_UPDATE_URL` overrides both.

`init` also points the repo's `core.hooksPath` at `.git/sloppy-hooks`. Its pre-commit runs `sloppy check` and the secret scan, then every hook hands over to the hooks git would otherwise run (a global `core.hooksPath` or `.git/hooks`).

## Agents

`sloppy rules` prints the instructions that make a coding agent record what it sets up, and `sloppy rules --install` writes them between `<!-- sloppy:start -->` markers into `~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md` and `~/.gemini/GEMINI.md` where those folders exist. Other agents: paste `sloppy rules` into their instructions.

The workflow an agent follows: `sloppy new`, fill in the entry, `sloppy save`. `save` refuses to commit until `check` passes and the changed files hold no secrets: known token formats, and any value from `~/.config/sloppy/secrets.toml` or from the environment for a declared secret.

Order: `--repo` or `SLOPPY_REPO`, then a repo containing the current directory, then `repo` from the config, then `remote` (or `SLOPPY_REMOTE`). `--remote` skips the local ones.

## Use

```sh
sloppy                        # TUI, or `list` when not in a terminal
sloppy list [--kind K] [--tag T] [--state S] [--all]
sloppy info <entry>
sloppy install <entry> [--force]
sloppy uninstall <entry> [--force]
sloppy diff <entry>           # installed copy vs repo
sloppy run <entry> [command] [params]
sloppy logs <entry> [-f]
sloppy source                 # where the entries come from
sloppy check                  # validate manifests and the README table (local repo only)
sloppy readme [--write]
sloppy new <name> --kind K --summary S [--tag T] [--platform P]
sloppy save [-m message] [--push|--no-push]
sloppy guide                  # entry format
sloppy rules [--install]      # instructions for coding agents
sloppy init [folder] [--url <git url>]
sloppy self-update
```

Global flags: `--repo <path>`, `--remote`, `--ref <branch|tag|commit>`, `--offline`.

`run` takes required params as positional arguments and the rest as `--name value`. `sloppy run <entry> <command> --help` lists them. With a single command the command name can be left out.

Headless installs never prompt: secrets come from the environment or `~/.config/sloppy/secrets.toml`, and changed files are refused unless `--force` is given.

TUI keys: `i` install, `u` uninstall, `r`/`enter` run (asks for params), `d` diff, `l` logs, `/` filter, `tab` details/README, `shift+↑↓` scroll, `ctrl+r` reload, `q` quit. In the run form, `tab` completes paths relative to the directory sloppy was started from. Install, uninstall and run hand the terminal over, so sudo and secret prompts work. The filter takes text plus `kind:`, `tag:`, `state:`, `platform:` and `all`. Only actions that apply to the selected entry are offered.

## States

| State | Meaning |
|---|---|
| installed | every file matches the repo and every unit is enabled, or the custom `status` check passed |
| drift | an installed file differs from the repo: run `sloppy diff`, then copy the change into the repo or reinstall |
| partial | some files or units are missing |
| absent | nothing installed |
| run-only | no install steps, only commands |
| manual | no scripted steps, the README has them |
| unavailable | not installed and a `requires` entry is missing on this machine |
| other-platform | not for this OS |

`unavailable` and `other-platform` entries are hidden unless `list --all`, `list --state`, or the TUI filter `all` or `state:` is used. `requires` is how an entry says which machine it belongs to: list whatever only that machine has (`steam`, `nvidia-smi`, or a path such as `~/Applications/App.AppImage`).

Install and uninstall refuse to touch a file that differs from the repo unless confirmed or given `--force`. The old copy is kept as `<file>.bak`. `link = true` files are symlinked from a local repo and copied from a fetched one.

## Release

```sh
sh release.sh
```

Bump `version` in `Cargo.toml` first. Builds the three assets with `cargo zigbuild` (Linux builds target glibc 2.31) and uploads them to the `sloppy-v<version>` release of `Earu/sloppy` with gh (`SLOPPY_RELEASES` overrides the repo).

## Entries

The format is in [docs/manifest.md](docs/manifest.md), also printed by `sloppy guide`.
