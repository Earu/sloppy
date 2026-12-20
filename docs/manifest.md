# Entry format

An entry is a folder at the root of the repo with a `manifest.toml` and a `README.md` (purpose, dependencies, install steps). `sloppy new` creates both.

```toml
summary = "One line for the tables"
kind = "service"                  # service, config or script
platforms = ["linux"]             # default; also "macos", "windows"
tags = ["audio"]
requires = ["jq"]                 # commands on PATH, or paths such as ~/Applications/x.AppImage
secrets = ["API_TOKEN"]           # [API_TOKEN] in files, filled from env or ~/.config/sloppy/secrets.toml, else prompted

files = [
  { src = "x.sh", dest = "~/.local/bin/" },                       # trailing / keeps the file name
  { src = "x.conf", dest = "/etc/x.conf", mode = "644" },         # outside $HOME uses sudo
  { src = "tool", dest = "~/.local/bin/", link = true },          # symlink to the local repo's file
  { src = "conf.toml", dest = "~/.config/x/", compare = false },  # rewritten at runtime, only checked for presence
]
enable = ["x.service"]            # systemctl --user enable --now
enable_system = []                # sudo systemctl enable --now
enable_now = true                 # false: enable only
post_install = ["systemctl --user restart wireplumber"]
pre_uninstall = []
post_uninstall = []
note = "Shown after install"

[[commands]]
name = "report"
summary = "What it does"
run = '"$SLOPPY_ENTRY"/report.sh {hours} {verbose} {out}'   # sh -c in the current directory, values shell-quoted
params = [
  { name = "hours", default = "24", help = "..." },
  { name = "verbose", flag = "-v" },            # checkbox, adds -v when set
  { name = "out", option = "-o" },              # adds -o <value> when given
  { name = "files", required = true, multiple = true },
]
```

Entries that need more than copying files use `install`, `uninstall` and `status` shell commands instead of `files` and units. `status` exits 0 when installed and also works alone, for a change that cannot be scripted. These and the hooks run in the entry folder.
Commands run in the directory `sloppy` was started from, so relative paths in params work. `$SLOPPY_ENTRY` is the entry folder; `check` rejects `./` in `run`.

## Windows

- Commands, hooks and `install`/`uninstall`/`status` run in PowerShell (`pwsh` if installed, else Windows PowerShell), and param values are quoted for it. The entry folder is `$env:SLOPPY_ENTRY`.
- PowerShell exits 0 whenever the last command ran, whatever it returned: a `status` check ends with `exit 1` when not installed, such as `if (Test-Path "$HOME\x") { exit 0 } else { exit 1 }`.
- `dest` takes `~/`, `%APPDATA%` and other environment variables. Files are copied, `link = true` included, and there is no sudo: run sloppy as administrator for destinations outside your profile.
- `enable` and `enable_system` are systemd units, so Linux only. Windows services and scheduled tasks go in `install`/`uninstall`/`status`.
- Config and secrets: `%APPDATA%\sloppy`. Cache: `%LOCALAPPDATA%\sloppy`.

`requires` decides which machines see the entry: list what only those machines have (`steam`, `nvidia-smi`, a path). An entry that is not installed and misses a requirement is hidden.

Scripts take their inputs as arguments: no hardcoded personal paths. Installed executables are named without an extension (`mdl-info`, not `mdl_info.py`) and committed executable.

Every entry must give sloppy something to install, check or run. `sloppy check` validates all of this, and `sloppy save` refuses to commit until it passes.
