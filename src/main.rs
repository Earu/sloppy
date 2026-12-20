mod manifest;
mod ops;
mod source;
mod sys;
mod tui;
mod workflow;

use std::collections::HashMap;
use std::fs;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};

use anyhow::{Result, anyhow, bail};
use clap::{Arg, ArgAction, Parser, Subcommand};

use manifest::{Entry, find, load_all, tilde};
use ops::{Value, unit_enabled};
use source::Repo;

const UPDATE_URL: &str = "https://github.com/Earu/sloppy/releases/latest/download";

#[derive(Parser)]
#[command(name = "sloppy", version, about = "Record what coding agents set up on your machines, then install, remove and run it")]
struct Cli {
    #[arg(long, global = true, help = "use this repo instead of the one found from the current directory or the config")]
    repo: Option<PathBuf>,
    #[arg(long, global = true, help = "fetch the configured remote even when a local repo is available")]
    remote: bool,
    #[arg(long = "ref", global = true, help = "branch, tag or commit to fetch (default: the config's ref, else main)")]
    git_ref: Option<String>,
    #[arg(long, global = true, help = "use the cached copy, no network")]
    offline: bool,
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    #[command(about = "Set up the repo sloppy works on: create or clone it in a folder, or only fetch a remote")]
    Init {
        #[arg(help = "folder for the repo (created, or cloned from --url)")]
        path: Option<PathBuf>,
        #[arg(long, help = "git URL of the repo")]
        url: Option<String>,
        #[arg(long, help = "sloppy save also pushes")]
        auto_push: bool,
    },
    #[command(about = "Create an entry folder with a manifest and a README")]
    New {
        name: String,
        #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(manifest::KINDS))]
        kind: String,
        #[arg(long)]
        summary: String,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long = "platform", value_parser = clap::builder::PossibleValuesParser::new(manifest::PLATFORMS))]
        platforms: Vec<String>,
    },
    #[command(about = "Check, scan for secrets, commit everything and push if configured")]
    Save {
        #[arg(short, long)]
        message: Option<String>,
        #[arg(long, conflicts_with = "no_push", help = "push even if auto_push is off")]
        push: bool,
        #[arg(long, help = "do not push even if auto_push is on")]
        no_push: bool,
    },
    #[command(about = "Print the entry format")]
    Guide,
    #[command(about = "Print the instructions for coding agents")]
    Rules {
        #[arg(long, help = "write them into ~/.claude/CLAUDE.md, ~/.codex/AGENTS.md and ~/.gemini/GEMINI.md where those folders exist")]
        install: bool,
    },
    #[command(hide = true)]
    Hook { name: String },
    #[command(about = "List entries with their install state")]
    List {
        #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(manifest::KINDS))]
        kind: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(ops::STATES))]
        state: Option<String>,
        #[arg(long, help = "include entries for other platforms or with missing requirements")]
        all: bool,
    },
    #[command(about = "Show an entry's files, units, commands and state")]
    Info { entry: String },
    #[command(about = "Install an entry")]
    Install {
        entry: String,
        #[arg(long, help = "replace changed files without asking (keeps .bak copies)")]
        force: bool,
    },
    #[command(about = "Remove an installed entry")]
    Uninstall {
        entry: String,
        #[arg(long, help = "remove changed files without asking (keeps .bak copies)")]
        force: bool,
    },
    #[command(about = "Diff installed files against the repo")]
    Diff { entry: String },
    #[command(about = "Run one of an entry's commands: sloppy run <entry> [command] [params]")]
    Run {
        entry: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    #[command(about = "Journal of an entry's systemd units")]
    Logs {
        entry: String,
        #[arg(short, long)]
        follow: bool,
    },
    #[command(about = "Validate every manifest and the README table (local repo only)")]
    Check,
    #[command(about = "Print the README entry table")]
    Readme {
        #[arg(long, help = "update README.md in place (local repo only)")]
        write: bool,
    },
    #[command(about = "Interactive terminal UI")]
    Tui,
    #[command(about = "Show where the entries come from")]
    Source,
    #[command(name = "self-update", about = "Replace this binary with the latest release (needs curl)")]
    SelfUpdate,
}

fn colored(text: &str, state: &str) -> String {
    if !std::io::stdout().is_terminal() || std::env::var_os("NO_COLOR").is_some() {
        return text.to_string();
    }
    let rgb = match state {
        "installed" | "ok" | "enabled" => "255;176;64",
        "drift" | "partial" | "differs" | "missing" => "255;84;56",
        "run-only" => "236;196;150",
        _ => "140;90;55",
    };
    format!("\x1b[38;2;{rgb}m{text}\x1b[0m")
}

fn asset_name() -> String {
    format!("sloppy-{}-{}{}", std::env::consts::ARCH, manifest::platform(), std::env::consts::EXE_SUFFIX)
}

fn command_values(entry: &Entry, cmd: &manifest::Command, argv: &[String]) -> HashMap<String, Value> {
    let mut parser = clap::Command::new(format!("sloppy run {} {}", entry.name, cmd.name))
        .about(cmd.summary.clone())
        .no_binary_name(true);
    for p in &cmd.params {
        let long = p.name.replace('_', "-");
        let mut arg = Arg::new(p.name.clone()).help(p.help.clone());
        arg = if p.flag.is_some() {
            arg.long(long).action(ArgAction::SetTrue)
        } else if p.required {
            arg.required(true).num_args(if p.multiple { 1..=usize::MAX } else { 1..=1 })
        } else {
            let arg = arg.long(long).num_args(if p.multiple { 1..=usize::MAX } else { 1..=1 });
            match &p.default {
                Some(d) => arg.help(format!("{} (default: {d})", p.help)),
                None => arg,
            }
        };
        parser = parser.arg(arg);
    }
    let matches = parser.try_get_matches_from(argv).unwrap_or_else(|e| e.exit());
    cmd.params.iter().filter_map(|p| {
        let value = if p.flag.is_some() {
            Value::Flag(matches.get_flag(&p.name))
        } else if p.multiple {
            Value::Many(matches.get_many::<String>(&p.name)?.cloned().collect())
        } else {
            Value::One(matches.get_one::<String>(&p.name)?.clone())
        };
        Some((p.name.clone(), value))
    }).collect()
}

fn info(entry: &Entry) {
    let st = ops::status(entry);
    println!("{}: {}", entry.name, entry.summary);
    println!("kind: {}   platforms: {}   status: {}", entry.kind, entry.platforms.join(", "), colored(st.state, st.state));
    if !entry.tags.is_empty() {
        println!("tags: {}", entry.tags.join(", "));
    }
    if !entry.requires.is_empty() {
        let reqs: Vec<String> = entry.requires.iter()
            .map(|c| if st.missing.contains(c) { colored(&format!("{c} (missing)"), "missing") } else { c.clone() })
            .collect();
        println!("requires: {}", reqs.join(", "));
    }
    if !entry.secrets.is_empty() {
        println!("secrets: {}", entry.secrets.join(", "));
    }
    if !st.files.is_empty() {
        println!("files:");
        for (spec, state) in entry.files.iter().zip(&st.files) {
            let arrow = if spec.link { "->" } else { "=>" };
            println!("  {} {} {arrow} {}", colored(&format!("{:<10}", state.as_str()), state.as_str()), spec.rel, tilde(&spec.dest));
        }
    }
    if !st.units.is_empty() {
        println!("units:");
        for (unit, user, state) in &st.units {
            let key = if unit_enabled(state) { "ok" } else { "missing" };
            println!("  {} {unit}{}", colored(&format!("{state:<10}"), key), if *user { "" } else { " (system)" });
        }
    }
    if let Some(cmd) = &entry.install_cmd {
        println!("install: {cmd}");
    }
    if let Some(cmd) = &entry.uninstall_cmd {
        println!("uninstall: {cmd}");
    }
    for cmd in &entry.commands {
        println!("command {}: {}", cmd.name, cmd.summary);
        for p in &cmd.params {
            let mut bits = vec![if p.flag.is_some() {
                "flag".to_string()
            } else if p.required {
                "required".into()
            } else if let Some(d) = &p.default {
                format!("default {d}")
            } else {
                "optional".into()
            }];
            if p.multiple {
                bits.push("multiple".into());
            }
            println!("    {} ({}) {}", p.name, bits.join(", "), p.help);
        }
    }
    if !entry.note.is_empty() {
        println!("note: {}", entry.note);
    }
}

fn self_update() -> Result<()> {
    let base = match std::env::var("SLOPPY_UPDATE_URL") {
        Ok(url) => url,
        Err(_) => source::load_config()?.update_url.unwrap_or_else(|| UPDATE_URL.into()),
    };
    let url = format!("{}/{}", base.trim_end_matches('/'), asset_name());
    let exe = if cfg!(windows) { std::env::current_exe()? } else { fs::canonicalize(std::env::current_exe()?)? };
    let (staged, old) = if cfg!(windows) {
        (exe.with_extension("new.exe"), exe.with_extension("old.exe"))
    } else {
        (PathBuf::from(format!("{}.new", exe.display())), PathBuf::new())
    };
    if cfg!(windows) {
        let _ = fs::remove_file(&old);
    }
    let result = (|| -> Result<Option<String>> {
        let output = std::process::Command::new("curl")
            .args(["-fsSL", "--retry", "2", "-o"]).arg(&staged).arg(&url)
            .stdin(Stdio::null()).output()
            .map_err(|e| anyhow!("self-update needs curl ({e})"))?;
        if !output.status.success() {
            bail!("downloading {url}: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        sys::set_mode(&staged, 0o755)?;
        let output = std::process::Command::new(&staged).arg("--version").stdin(Stdio::null()).output();
        let version = output.as_ref().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        if !output.is_ok_and(|o| o.status.success()) || !version.starts_with("sloppy ") {
            bail!("{url} is not a sloppy binary for this machine");
        }
        Ok((version != format!("sloppy {}", env!("CARGO_PKG_VERSION"))).then_some(version))
    })();
    match result {
        Ok(Some(version)) => {
            if cfg!(windows) {
                fs::rename(&exe, &old)?;
            }
            fs::rename(&staged, &exe)?;
            println!("sloppy {} -> {} ({})", env!("CARGO_PKG_VERSION"), version.trim_start_matches("sloppy "), tilde(&exe));
            Ok(())
        }
        Ok(None) => {
            let _ = fs::remove_file(&staged);
            println!("sloppy {} is the latest release", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_file(&staged);
            Err(e)
        }
    }
}

fn require_local(repo: &Repo, what: &str) -> Result<()> {
    if !repo.local() {
        bail!("{what} works on a local repo: run it inside one, pass --repo, or set one with `sloppy init <folder>`");
    }
    Ok(())
}

fn real_main() -> Result<i32> {
    let cli = Cli::parse();
    let action = cli.action.unwrap_or_else(|| {
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() { Action::Tui } else { Action::List { kind: None, tag: None, state: None, all: false } }
    });
    match action {
        Action::SelfUpdate => {
            self_update()?;
            return Ok(0);
        }
        Action::Init { path, url, auto_push } => {
            source::init(path, url, cli.git_ref, auto_push)?;
            return Ok(0);
        }
        Action::Guide => {
            print!("{}", workflow::GUIDE);
            return Ok(0);
        }
        Action::Rules { install } => {
            if install {
                let written = workflow::install_rules()?;
                if written.is_empty() {
                    println!("Already up to date");
                }
                for path in written {
                    println!("Updated {path}");
                }
            } else {
                print!("{}", workflow::RULES);
            }
            return Ok(0);
        }
        _ => {}
    }
    let repo = source::resolve(&source::Options {
        repo: cli.repo, remote: cli.remote, git_ref: cli.git_ref, offline: cli.offline,
    })?;
    let root = repo.root.clone();
    match action {
        Action::List { kind, tag, state, all } => {
            let (entries, errors) = load_all(&root)?;
            for e in errors {
                eprintln!("sloppy: {e}");
            }
            let show_all = all || state.is_some();
            let rows: Vec<(Entry, &'static str)> = entries.into_iter()
                .filter(|e| kind.as_ref().is_none_or(|k| &e.kind == k))
                .filter(|e| tag.as_ref().is_none_or(|t| e.tags.contains(t)))
                .map(|e| { let s = ops::status(&e).state; (e, s) })
                .filter(|(_, s)| state.as_ref().is_none_or(|w| s == w))
                .filter(|(_, s)| show_all || !ops::HIDDEN.contains(s))
                .collect();
            let width = rows.iter().map(|(e, _)| e.name.len()).max().unwrap_or(4);
            for (e, s) in rows {
                println!("{:<width$}  {:<7}  {}  {}", e.name, e.kind, colored(&format!("{s:<14}"), s), e.summary);
            }
        }
        Action::Info { entry } => info(&find(&root, &entry)?),
        Action::Install { entry, force } => ops::install(&find(&root, &entry)?, &repo, force, true)?,
        Action::Uninstall { entry, force } => ops::uninstall(&find(&root, &entry)?, force, true)?,
        Action::Diff { entry } => {
            let text = ops::diff(&find(&root, &entry)?);
            print!("{text}");
            return Ok(if text.is_empty() { 0 } else { 1 });
        }
        Action::Run { entry, args } => {
            let entry = find(&root, &entry)?;
            if entry.commands.is_empty() {
                bail!("{} has no commands", entry.name);
            }
            let mut args = args;
            let cmd = if args.first().is_some_and(|a| entry.commands.iter().any(|c| &c.name == a)) {
                entry.command(&args.remove(0))?.clone()
            } else if entry.commands.len() == 1 {
                entry.commands[0].clone()
            } else {
                let names: Vec<&str> = entry.commands.iter().map(|c| c.name.as_str()).collect();
                bail!("pick a command: {}", names.join(", "));
            };
            let values = command_values(&entry, &cmd, &args);
            return ops::run_command(&entry, &cmd, &values);
        }
        Action::Logs { entry, follow } => {
            let argv = ops::logs_argv(&find(&root, &entry)?, follow)?;
            let status = std::process::Command::new(&argv[0]).args(&argv[1..]).status()?;
            return Ok(status.code().unwrap_or(1));
        }
        Action::Check => {
            require_local(&repo, "check")?;
            let problems = ops::check(&root)?;
            for p in &problems {
                println!("{p}");
            }
            if problems.is_empty() {
                println!("{} entries, no problems", load_all(&root)?.0.len());
                return Ok(0);
            }
            return Ok(1);
        }
        Action::Readme { write } => {
            let (entries, _) = load_all(&root)?;
            if write {
                require_local(&repo, "readme --write")?;
                fs::write(root.join("README.md"), ops::readme_with_table(&root, &entries)?)?;
            } else {
                println!("{}", ops::readme_table(&entries));
            }
        }
        Action::New { name, kind, summary, tags, platforms } => {
            require_local(&repo, "new")?;
            workflow::new(&root, &name, &kind, &summary, &tags, &platforms)?;
        }
        Action::Save { message, push, no_push } => {
            require_local(&repo, "save")?;
            let push = if push { Some(true) } else if no_push { Some(false) } else { None };
            return workflow::save(&root, message, push);
        }
        Action::Hook { name } => {
            require_local(&repo, "hook")?;
            if name != "pre-commit" {
                bail!("unknown hook {name}");
            }
            return workflow::pre_commit(&root);
        }
        Action::Source => println!("{}", repo.describe()),
        Action::Tui => tui::run(repo)?,
        Action::SelfUpdate | Action::Init { .. } | Action::Guide | Action::Rules { .. } => unreachable!(),
    }
    Ok(0)
}

fn main() -> ExitCode {
    sys::default_sigpipe();
    match real_main() {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(e) => {
            eprintln!("sloppy: {e:#}");
            ExitCode::from(1)
        }
    }
}
