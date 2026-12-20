use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Result, anyhow, bail};
use regex::Regex;

use crate::manifest::{self, Entry, FileSpec, KINDS, PLATFORMS, load_secret_store, tilde};
use crate::source::Repo;
use crate::sys;

pub const STATES: [&str; 8] = ["installed", "drift", "partial", "absent", "run-only", "manual", "unavailable", "other-platform"];
pub const HIDDEN: [&str; 2] = ["unavailable", "other-platform"];
const ENABLED: [&str; 5] = ["enabled", "enabled-runtime", "alias", "linked", "linked-runtime"];
pub const TABLE_START: &str = "<!-- entries:start -->";
pub const TABLE_END: &str = "<!-- entries:end -->";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileState {
    Ok,
    Missing,
    Differs,
    Unreadable,
}

impl FileState {
    pub fn as_str(self) -> &'static str {
        match self {
            FileState::Ok => "ok",
            FileState::Missing => "missing",
            FileState::Differs => "differs",
            FileState::Unreadable => "unreadable",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Status {
    pub state: &'static str,
    pub files: Vec<FileState>,
    pub units: Vec<(String, bool, String)>,
    pub missing: Vec<String>,
}

pub fn unit_enabled(state: &str) -> bool {
    ENABLED.contains(&state)
}

pub fn which(cmd: &str) -> bool {
    if cmd.contains('/') || (cfg!(windows) && cmd.contains('\\')) {
        return manifest::expand(cmd).exists();
    }
    let Some(path) = std::env::var_os("PATH") else { return false };
    let mut names = vec![cmd.to_string()];
    if cfg!(windows) && Path::new(cmd).extension().is_none() {
        let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        names.extend(exts.split(';').filter(|e| !e.is_empty()).map(|e| format!("{cmd}{}", e.to_lowercase())));
    }
    std::env::split_paths(&path).any(|dir| names.iter().any(|n| sys::executable(&dir.join(n))))
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

pub fn matches(entry: &Entry, repo: &[u8], live: &[u8]) -> bool {
    if repo == live {
        return true;
    }
    let names: Vec<&String> = entry.secrets.iter()
        .filter(|n| contains(repo, format!("[{n}]").as_bytes()))
        .collect();
    if names.is_empty() {
        return false;
    }
    let (Ok(repo), Ok(live)) = (std::str::from_utf8(repo), std::str::from_utf8(live)) else { return false };
    let alternatives: Vec<String> = names.iter().map(|n| regex::escape(&format!("[{n}]"))).collect();
    let splitter = Regex::new(&alternatives.join("|")).unwrap();
    let pattern: Vec<String> = splitter.split(repo).map(regex::escape).collect();
    Regex::new(&format!("(?s)^{}$", pattern.join("[^\n]*"))).is_ok_and(|re| re.is_match(live))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

pub fn file_state(entry: &Entry, spec: &FileSpec) -> FileState {
    let dest = &spec.dest;
    if fs::symlink_metadata(dest).is_err() {
        return FileState::Missing;
    }
    if spec.link && dest.is_symlink() && same_file(dest, &spec.src) {
        return FileState::Ok;
    }
    if !spec.compare {
        return FileState::Ok;
    }
    let live = match fs::read(dest) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return FileState::Unreadable,
        Err(_) => return FileState::Differs,
    };
    match fs::read(&spec.src) {
        Ok(repo) if matches(entry, &repo, &live) => FileState::Ok,
        _ => FileState::Differs,
    }
}

pub fn unit_state(unit: &str, user: bool) -> String {
    if !which("systemctl") {
        return "unknown".into();
    }
    let mut cmd = Command::new("systemctl");
    if user {
        cmd.arg("--user");
    }
    match cmd.args(["is-enabled", unit]).stderr(Stdio::null()).output() {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if text.is_empty() { "not-found".into() } else { text }
        }
        Err(_) => "unknown".into(),
    }
}

pub fn missing(entry: &Entry) -> Vec<String> {
    entry.requires.iter().filter(|c| !which(c)).cloned().collect()
}

pub fn probably_hidden(entry: &Entry) -> bool {
    !entry.supported() || !missing(entry).is_empty()
}

pub fn status(entry: &Entry) -> Status {
    let mut st = base_status(entry);
    if !st.missing.is_empty() && matches!(st.state, "absent" | "manual" | "run-only") {
        st.state = "unavailable";
    }
    st
}

fn base_status(entry: &Entry) -> Status {
    let mut st = Status { state: "manual", files: vec![], units: vec![], missing: missing(entry) };
    if !entry.supported() {
        st.state = "other-platform";
        return st;
    }
    if let Some(cmd) = &entry.status_cmd {
        let ok = sys::shell(cmd).current_dir(&entry.dir)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .status().is_ok_and(|s| s.success());
        st.state = if ok { "installed" } else { "absent" };
        return st;
    }
    if !entry.installable() {
        st.state = if entry.commands.is_empty() { "manual" } else { "run-only" };
        return st;
    }
    st.files = entry.files.iter().map(|f| file_state(entry, f)).collect();
    st.units = entry.units().into_iter().map(|(u, user)| {
        let s = unit_state(&u, user);
        (u, user, s)
    }).collect();
    let present: Vec<bool> = st.files.iter().map(|s| *s != FileState::Missing)
        .chain(st.units.iter().map(|(_, _, s)| unit_enabled(s)))
        .collect();
    st.state = if st.files.contains(&FileState::Differs) {
        "drift"
    } else if present.iter().all(|p| *p) {
        "installed"
    } else if !present.iter().any(|p| *p) {
        "absent"
    } else {
        "partial"
    };
    st
}

pub fn file_diff(entry: &Entry, spec: &FileSpec) -> String {
    let (live, repo) = match (fs::read(&spec.dest), fs::read(&spec.src)) {
        (Ok(l), Ok(r)) => (l, r),
        (Err(e), _) => return format!("{}: {e}\n", tilde(&spec.dest)),
        (_, Err(e)) => return format!("{}/{}: {e}\n", entry.name, spec.rel),
    };
    let (Ok(live), Ok(repo)) = (String::from_utf8(live), String::from_utf8(repo)) else {
        return format!("Binary files {} and {}/{} differ\n", tilde(&spec.dest), entry.name, spec.rel);
    };
    similar::TextDiff::from_lines(&live, &repo).unified_diff()
        .header(&format!("installed {}", tilde(&spec.dest)), &format!("repo {}/{}", entry.name, spec.rel))
        .to_string()
}

pub fn diff(entry: &Entry) -> String {
    entry.files.iter().filter(|f| file_state(entry, f) == FileState::Differs).map(|f| file_diff(entry, f)).collect()
}

pub fn say(text: &str) {
    println!("{text}");
    let _ = std::io::stdout().flush();
}

#[cfg_attr(windows, allow(dead_code))]
fn run(argv: &[&str], sudo: bool, show: Option<String>) -> Result<()> {
    let sudo = sudo && !sys::is_root();
    let mut full: Vec<&str> = Vec::new();
    if sudo {
        full.push("sudo");
    }
    full.extend_from_slice(argv);
    let shown = match show {
        Some(s) if sudo => format!("sudo {s}"),
        Some(s) => s,
        None => full.join(" "),
    };
    say(&format!("$ {shown}"));
    let status = Command::new(full[0]).args(&full[1..]).status()?;
    if !status.success() {
        bail!("failed with exit code {}: {}", status.code().unwrap_or(-1), full.join(" "));
    }
    Ok(())
}

pub fn sh(command: &str, cwd: &Path) -> Result<()> {
    say(&format!("$ {command}"));
    let status = sys::shell(command).current_dir(cwd).status()?;
    if !status.success() {
        bail!("failed with exit code {}: {command}", status.code().unwrap_or(-1));
    }
    Ok(())
}

fn interactive_tty() -> bool {
    std::io::stdin().is_terminal()
}

pub fn confirm(question: &str, interactive: bool) -> bool {
    if !(interactive && interactive_tty()) {
        return false;
    }
    print!("{question} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
}

#[cfg(windows)]
fn read_hidden(prompt: &str) -> Result<String> {
    use ratatui::crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, read};
    use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode};
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    enable_raw_mode()?;
    let mut line = String::new();
    let result = loop {
        match read() {
            Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => match key.code {
                KeyCode::Enter => break Ok(()),
                KeyCode::Esc => break Err(anyhow!("cancelled")),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break Err(anyhow!("cancelled")),
                KeyCode::Backspace => {
                    line.pop();
                }
                KeyCode::Char(c) => line.push(c),
                _ => {}
            },
            Ok(Event::Paste(text)) => line.push_str(&text),
            Ok(_) => {}
            Err(e) => break Err(e.into()),
        }
    };
    disable_raw_mode()?;
    println!();
    result.map(|_| line)
}

#[cfg(unix)]
fn read_hidden(prompt: &str) -> Result<String> {
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    let tty = || fs::File::open("/dev/tty");
    let _ = Command::new("stty").arg("-echo").stdin(tty()?).status();
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    let _ = Command::new("stty").arg("echo").stdin(tty()?).status();
    println!();
    read?;
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

pub fn resolve_secrets(entry: &Entry, interactive: bool) -> Result<HashMap<String, String>> {
    let mut values = HashMap::new();
    let mut store: Option<HashMap<String, String>> = None;
    for name in &entry.secrets {
        let mut value = std::env::var(name).ok();
        if value.is_none() {
            value = store.get_or_insert_with(load_secret_store).get(name).cloned();
        }
        let value = match value {
            Some(v) => v,
            None if interactive && interactive_tty() => read_hidden(&format!("{name} (input hidden): "))?,
            None => bail!("{} needs {name}: set it in the environment or in {}", entry.name,
                          tilde(&manifest::config_dir().join("secrets.toml"))),
        };
        values.insert(name.clone(), value);
    }
    Ok(values)
}

fn render(data: Vec<u8>, values: &HashMap<String, String>) -> Result<Vec<u8>> {
    if values.is_empty() {
        return Ok(data);
    }
    let mut text = String::from_utf8(data).map_err(|_| anyhow!("secrets can only be filled into text files"))?;
    for (name, value) in values {
        text = text.replace(&format!("[{name}]"), value);
    }
    Ok(text.into_bytes())
}

fn require_supported(entry: &Entry) -> Result<()> {
    if !entry.supported() {
        bail!("{} is for {}, this is {}", entry.name, entry.platforms.join(", "), manifest::platform());
    }
    Ok(())
}

fn touches_units(entry: &Entry, user: bool) -> bool {
    let roots: Vec<PathBuf> = if user {
        vec![manifest::home().join(".config/systemd/user")]
    } else {
        vec![PathBuf::from("/etc/systemd/system"), PathBuf::from("/usr/local/lib/systemd/system")]
    };
    let units = if user { &entry.enable } else { &entry.enable_system };
    !units.is_empty() || entry.files.iter().any(|f| roots.iter().any(|r| f.dest.starts_with(r)))
}

fn daemon_reload(entry: &Entry) -> Result<()> {
    if !which("systemctl") {
        return Ok(());
    }
    if touches_units(entry, true) {
        run(&["systemctl", "--user", "daemon-reload"], false, None)?;
    }
    if touches_units(entry, false) {
        run(&["systemctl", "daemon-reload"], true, None)?;
    }
    Ok(())
}

fn systemctl(user: bool, args: &[&str]) -> Result<()> {
    let mut argv = vec!["systemctl"];
    if user {
        argv.push("--user");
    }
    argv.extend_from_slice(args);
    run(&argv, !user, None)
}

#[cfg(unix)]
fn fs_op(argv: &[&str], sudo: bool, shown: String, _native: impl FnOnce() -> std::io::Result<()>) -> Result<()> {
    run(argv, sudo, Some(shown))
}

#[cfg(windows)]
fn fs_op(_argv: &[&str], _sudo: bool, shown: String, native: impl FnOnce() -> std::io::Result<()>) -> Result<()> {
    say(&format!("$ {shown}"));
    native().map_err(|e| anyhow!("{shown}: {e}"))
}

fn backup(spec: &FileSpec) -> Result<()> {
    let target = PathBuf::from(format!("{}.bak", spec.dest.display()));
    let (dest, target_str) = (spec.dest.display().to_string(), target.display().to_string());
    fs_op(&["mv", "-f", &dest, &target_str], spec.system(), format!("mv {} {}", tilde(&spec.dest), tilde(&target)), || {
        let _ = fs::remove_file(&target);
        fs::rename(&spec.dest, &target)
    })
}

fn temp_path() -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    std::env::temp_dir().join(format!("sloppy-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)))
}

fn put_file(entry: &Entry, spec: &FileSpec, values: &HashMap<String, String>, link: bool) -> Result<()> {
    let sudo = spec.system();
    let dest = spec.dest.display().to_string();
    if let Some(parent) = spec.dest.parent().filter(|p| !p.is_dir()) {
        let parent_str = parent.display().to_string();
        fs_op(&["mkdir", "-p", &parent_str], sudo, format!("mkdir -p {}", tilde(parent)), || fs::create_dir_all(parent))?;
    }
    if link {
        let src = fs::canonicalize(&spec.src)?.display().to_string();
        return fs_op(&["ln", "-sfn", &src, &dest], sudo, format!("ln -s {} {}", tilde(&spec.src), tilde(&spec.dest)),
                     || Err(std::io::Error::other("symlinks are not supported here")));
    }
    let src_meta = fs::metadata(&spec.src)?;
    let mode = spec.mode.unwrap_or(if sys::mode(&src_meta) & 0o111 != 0 { 0o755 } else { 0o644 });
    let data = render(fs::read(&spec.src)?, values)?;
    let tmp = temp_path();
    {
        let mut file = sys::create_private(&tmp)?;
        file.write_all(&data)?;
    }
    let tmp_str = tmp.display().to_string();
    let mode_str = format!("{mode:o}");
    if spec.dest.is_symlink() {
        fs_op(&["rm", "-f", &dest], sudo, format!("rm -f {}", tilde(&spec.dest)), || fs::remove_file(&spec.dest))?;
    }
    let shown = if cfg!(windows) {
        format!("copy {}/{} {}", entry.name, spec.rel, tilde(&spec.dest))
    } else {
        format!("install -m {mode_str} {}/{} {}", entry.name, spec.rel, tilde(&spec.dest))
    };
    let result = fs_op(&["install", "-m", &mode_str, &tmp_str, &dest], sudo, shown, || fs::copy(&tmp, &spec.dest).map(|_| ()));
    let _ = fs::remove_file(&tmp);
    result
}

fn remove_file(spec: &FileSpec) -> Result<()> {
    let dest = spec.dest.display().to_string();
    fs_op(&["rm", "-f", &dest], spec.system(), format!("rm -f {}", tilde(&spec.dest)), || fs::remove_file(&spec.dest))?;
    if let Some(parent) = spec.dest.parent() {
        let empty = fs::read_dir(parent).is_ok_and(|mut d| d.next().is_none());
        if !spec.system() && parent.extension().is_some_and(|e| e == "d") && empty {
            fs::remove_dir(parent)?;
            say(&format!("$ rmdir {}", tilde(parent)));
        }
    }
    Ok(())
}

pub fn install(entry: &Entry, repo: &Repo, force: bool, interactive: bool) -> Result<()> {
    require_supported(entry)?;
    if !entry.installable() {
        bail!("{} has no install steps, follow {}/README.md", entry.name, entry.name);
    }
    let missing: Vec<&String> = entry.requires.iter().filter(|c| !which(c)).collect();
    if !missing.is_empty() {
        say(&format!("warning: not found on PATH: {}", missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
    }
    if let Some(cmd) = &entry.install_cmd {
        sh(cmd, &entry.dir)?;
    } else {
        let values = resolve_secrets(entry, interactive)?;
        let drifted: Vec<bool> = entry.files.iter().map(|f| file_state(entry, f) == FileState::Differs).collect();
        let count = drifted.iter().filter(|d| **d).count();
        if count > 0 && !force {
            say(&diff(entry));
            if !confirm(&format!("{count} installed file(s) differ from the repo. Overwrite (old copies kept as .bak)?"), interactive) {
                bail!("nothing changed: installed files differ from the repo (see the diff, or use --force)");
            }
        }
        for (spec, drift) in entry.files.iter().zip(&drifted) {
            if *drift {
                backup(spec)?;
            }
            put_file(entry, spec, &values, spec.link && repo.local() && cfg!(unix))?;
        }
        daemon_reload(entry)?;
        for (user, units) in [(true, &entry.enable), (false, &entry.enable_system)] {
            if !units.is_empty() {
                let mut args = vec!["enable"];
                if entry.enable_now {
                    args.push("--now");
                }
                args.extend(units.iter().map(|s| s.as_str()));
                systemctl(user, &args)?;
            }
        }
        for cmd in &entry.post_install {
            sh(cmd, &entry.dir)?;
        }
    }
    if !entry.note.is_empty() {
        say(&format!("\nnote: {}", entry.note));
    }
    Ok(())
}

pub fn uninstall(entry: &Entry, force: bool, interactive: bool) -> Result<()> {
    require_supported(entry)?;
    if !entry.uninstallable() {
        bail!("{} has no uninstall steps, follow {}/README.md", entry.name, entry.name);
    }
    if let Some(cmd) = &entry.uninstall_cmd {
        return sh(cmd, &entry.dir);
    }
    let drifted: Vec<bool> = entry.files.iter().map(|f| file_state(entry, f) == FileState::Differs).collect();
    let count = drifted.iter().filter(|d| **d).count();
    if count > 0 && !force {
        say(&diff(entry));
        if !confirm(&format!("{count} installed file(s) differ from the repo. Remove anyway (old copies kept as .bak)?"), interactive) {
            bail!("nothing changed: installed files differ from the repo (see the diff, or use --force)");
        }
    }
    for cmd in &entry.pre_uninstall {
        sh(cmd, &entry.dir)?;
    }
    for (user, units) in [(true, &entry.enable), (false, &entry.enable_system)] {
        let known: Vec<&str> = units.iter()
            .filter(|u| !matches!(unit_state(u, user).as_str(), "not-found" | "unknown"))
            .map(|s| s.as_str()).collect();
        if !known.is_empty() {
            let mut args = vec!["disable", "--now"];
            args.extend(known);
            systemctl(user, &args)?;
        }
    }
    for (spec, drift) in entry.files.iter().zip(&drifted) {
        if *drift {
            backup(spec)?;
        } else if fs::symlink_metadata(&spec.dest).is_ok() {
            remove_file(spec)?;
        }
    }
    daemon_reload(entry)?;
    for cmd in &entry.post_uninstall {
        sh(cmd, &entry.dir)?;
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub enum Value {
    One(String),
    Many(Vec<String>),
    Flag(bool),
}

pub fn render_command(cmd: &manifest::Command, values: &HashMap<String, Value>) -> Result<String> {
    let empty = |v: Option<&Value>| match v {
        None => true,
        Some(Value::One(s)) => s.is_empty(),
        Some(Value::Many(v)) => v.is_empty(),
        Some(Value::Flag(_)) => false,
    };
    let missing: Vec<&str> = cmd.params.iter()
        .filter(|p| p.required && empty(values.get(&p.name)))
        .map(|p| p.name.as_str()).collect();
    if !missing.is_empty() {
        bail!("{} needs: {}", cmd.name, missing.join(", "));
    }
    let placeholder = Regex::new(r"\{(\w+)\}").unwrap();
    Ok(placeholder.replace_all(&cmd.run, |c: &regex::Captures| {
        let Some(param) = cmd.params.iter().find(|p| p.name == c[1]) else { return c[0].to_string() };
        let given = values.get(&param.name).filter(|v| !empty(Some(v))).cloned();
        let value = given.or_else(|| param.default.clone().map(Value::One));
        if let Some(flag) = &param.flag {
            let on = match &value {
                Some(Value::Flag(b)) => *b,
                Some(Value::One(s)) => !matches!(s.as_str(), "" | "0" | "false"),
                Some(Value::Many(v)) => !v.is_empty(),
                None => false,
            };
            return if on { flag.clone() } else { String::new() };
        }
        let items = match value {
            Some(Value::One(s)) => vec![s],
            Some(Value::Many(v)) => v,
            _ => return String::new(),
        };
        let quoted = items.iter().map(|s| sys::quote(s)).collect::<Vec<_>>().join(" ");
        match &param.option {
            Some(opt) => format!("{opt} {quoted}"),
            None => quoted,
        }
    }).into_owned())
}

pub fn run_command(entry: &Entry, cmd: &manifest::Command, values: &HashMap<String, Value>) -> Result<i32> {
    require_supported(entry)?;
    let line = render_command(cmd, values)?;
    say(&format!("$ {line}"));
    let status = sys::shell(&line).env("SLOPPY_ENTRY", &entry.dir).status()?;
    Ok(status.code().unwrap_or(1))
}

pub fn logs_argv(entry: &Entry, follow: bool) -> Result<Vec<String>> {
    let user = !entry.enable.is_empty();
    let units = if user { &entry.enable } else { &entry.enable_system };
    if units.is_empty() {
        bail!("{} has no systemd units", entry.name);
    }
    let mut argv = vec!["journalctl".to_string()];
    if user {
        argv.push("--user".into());
    }
    for unit in units {
        argv.push("-u".into());
        argv.push(match unit.rsplit_once('.') {
            Some((stem, "timer" | "path")) => format!("{stem}.*"),
            _ => unit.clone(),
        });
    }
    argv.push(if follow { "-f" } else { "-e" }.into());
    Ok(argv)
}

pub fn readme_table(entries: &[Entry]) -> String {
    let mut rows = vec!["| Folder | Kind | Platform | What it does |".to_string(), "|---|---|---|---|".to_string()];
    for e in entries {
        rows.push(format!("| [{0}]({0}/) | {1} | {2} | {3} |", e.name, e.kind, e.platforms.join(", "), e.summary));
    }
    rows.join("\n")
}

pub fn readme_with_table(root: &Path, entries: &[Entry]) -> Result<String> {
    let text = fs::read_to_string(root.join("README.md"))?;
    let (Some(start), Some(end)) = (text.find(TABLE_START), text.find(TABLE_END)) else {
        bail!("README.md has no {TABLE_START} / {TABLE_END} markers");
    };
    if end < start {
        bail!("README.md markers are out of order");
    }
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let table = readme_table(entries).replace('\n', eol);
    Ok(format!("{}{eol}{table}{eol}{}", &text[..start + TABLE_START.len()], &text[end..]))
}

pub fn check(root: &Path) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    let mut entries = Vec::new();
    let placeholder = Regex::new(r"\{(\w+)\}").unwrap();
    let relative = Regex::new(r"(^|[\s;&|(])\.[/\\]").unwrap();
    for dir in manifest::entry_dirs(root)? {
        let name = dir.file_name().unwrap().to_string_lossy().to_string();
        if !dir.join("README.md").exists() {
            problems.push(format!("{name}: no README.md"));
        }
        let entry = match manifest::load_entry(&dir) {
            Ok(e) => e,
            Err(e) => {
                problems.push(e.to_string());
                continue;
            }
        };
        if entry.summary.is_empty() {
            problems.push(format!("{name}: no summary"));
        }
        if !KINDS.contains(&entry.kind.as_str()) {
            problems.push(format!("{name}: kind {:?} is not one of {}", entry.kind, KINDS.join(", ")));
        }
        for p in entry.platforms.iter().filter(|p| !PLATFORMS.contains(&p.as_str())) {
            problems.push(format!("{name}: unknown platform {p:?}"));
        }
        if !(entry.enable.is_empty() && entry.enable_system.is_empty()) && entry.platforms.iter().any(|p| p != "linux") {
            problems.push(format!("{name}: enable and enable_system are systemd units, so the entry can only be for linux"));
        }
        for f in entry.files.iter().filter(|f| !f.src.exists()) {
            problems.push(format!("{name}: {} does not exist", f.rel));
        }
        for cmd in &entry.commands {
            if relative.is_match(&cmd.run) {
                problems.push(format!("{name}: command {}: use \"$SLOPPY_ENTRY\"/ (PowerShell: \"$env:SLOPPY_ENTRY\\\") instead of ./", cmd.name));
            }
            let used: Vec<&str> = placeholder.captures_iter(&cmd.run).map(|c| c.get(1).unwrap().as_str()).collect();
            for p in cmd.params.iter().filter(|p| !used.contains(&p.name.as_str())) {
                problems.push(format!("{name}: command {}: param {:?} is not used in run", cmd.name, p.name));
            }
        }
        if !entry.declarative() && entry.install_cmd.is_none() && entry.status_cmd.is_none() && entry.commands.is_empty() {
            problems.push(format!("{name}: nothing to install, check or run (add files, install, status or commands)"));
        }
        if entry.uninstall_cmd.is_some() && entry.install_cmd.is_none() {
            problems.push(format!("{name}: uninstall without install"));
        }
        if entry.install_cmd.is_some() && entry.declarative() {
            problems.push(format!("{name}: install command and files/units are exclusive"));
        }
        for secret in &entry.secrets {
            let needle = format!("[{secret}]");
            if !entry.files.iter().any(|f| fs::read(&f.src).is_ok_and(|d| contains(&d, needle.as_bytes()))) {
                problems.push(format!("{name}: secret {secret} does not appear in any file"));
            }
        }
        entries.push(entry);
    }
    match readme_with_table(root, &entries) {
        Ok(text) if fs::read_to_string(root.join("README.md"))? != text => {
            problems.push("README.md: entry table is out of date (sloppy readme --write)".into())
        }
        Ok(_) => {}
        Err(e) => problems.push(e.to_string()),
    }
    Ok(problems)
}
