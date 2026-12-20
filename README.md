# sloppy

sloppy is a CLI and tool that aims to standardize everytime you ask a clanker to fix or do something on your machine.

It forces your agent to format what its doing a certain way so that you may install/uninstall/run easily without having to over-rely on them. It also makes the process reproducible because your changes are versioned and backed in git.

<img width="944" height="656" alt="image" src="https://github.com/user-attachments/assets/fee61511-a0b2-421e-a449-9264a977fd87" />

## For your agent

Use this prompt:

```
Install sloppy and set it up so that everything you set up on this machine gets recorded.

1. Install git if it is missing, then the binary (x86_64 or aarch64, Linux, macOS or Windows).

   Linux and macOS:

   mkdir -p ~/.local/bin
   curl -fsSL -o ~/.local/bin/sloppy "https://github.com/Earu/sloppy/releases/latest/download/sloppy-$(uname -m | sed s/arm64/aarch64/)-$(uname -s | sed 's/Darwin/macos/;s/Linux/linux/')"
   chmod +x ~/.local/bin/sloppy

   Windows (PowerShell; entry commands are PowerShell too):

   $dir = "$env:LOCALAPPDATA\Programs\sloppy"
   New-Item -Force -ItemType Directory $dir | Out-Null
   $arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "aarch64" } else { "x86_64" }
   curl.exe -fsSL -o "$dir\sloppy.exe" "https://github.com/Earu/sloppy/releases/latest/download/sloppy-$arch-windows.exe"
   $path = [Environment]::GetEnvironmentVariable("Path", "User")
   if ($path -notlike "*$dir*") { [Environment]::SetEnvironmentVariable("Path", "$path;$dir", "User") }
   $env:Path += ";$dir"

2. Ask me where my sloppy repo should live, whether I already have one on a git host, and whether saves should be pushed automatically (add --auto-push if so). Then:

   sloppy init ~/sloppy                    # new repo, or a clone I already have
   sloppy init ~/sloppy --url <git url>    # existing or empty remote repo

3. Install the rules into your global instructions:

   sloppy rules --install

   If your agent is not Claude Code, Codex or Gemini CLI, add the output of `sloppy rules` to your global instructions yourself.

From then on, every time you set something up on this machine outside a project (a service, a systemd unit, a config change, a script, a launch option, a system tweak):

   sloppy list                             # is it already recorded? then update that entry instead
   sloppy new <name> --kind service|config|script --summary "<one line>"
   sloppy guide                            # the manifest format

Put the files in the entry folder, fill in manifest.toml and README.md, then:

   sloppy check
   sloppy install <name>                   # or check that `sloppy info <name>` shows it installed
   sloppy save -m "<what changed>"

Only record what you set up. Do not scan the machine for things to record, and do not record what I changed by hand unless I ask.
Projects (apps, mods, game code) stay in their own repos. Only their reusable tools become script entries.
Scripts take their inputs as arguments: no hardcoded paths or names from this machine.
Secrets never go in the repo: write [SECRET_NAME] in the file and list the name under `secrets` in the manifest.
```
