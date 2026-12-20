## sloppy (mandatory)

Everything you set up on this machine outside a project (services, systemd units, configs, scripts, launch options, system tweaks) is recorded as an entry in the sloppy repo, in the same session. `sloppy source` shows the repo, `sloppy guide` the entry format.

- New entry: `sloppy new <name> --kind service|config|script --summary "<one line>"`, then fill in its `manifest.toml` and `README.md` (purpose, dependencies, install steps).
- Only record what you set up. Do not scan the machine for things to record, and do not record what the user changed by hand unless asked.
- Scripts take their inputs as arguments: no hardcoded paths or names from this machine.
- `requires` lists the commands or paths that only the machines it belongs on have.
- Secrets never go in the repo: write `[SECRET_NAME]` in the file and list the name under `secrets`.
- Changing something already recorded: update the entry too.
- Before finishing: `sloppy info <name>` shows it installed, then `sloppy save -m "<what changed>"` checks, commits and, if configured, pushes.
- Projects (apps, mods, game code, pipelines built for one asset) do not belong there. Only their reusable tools do, as a script entry.
