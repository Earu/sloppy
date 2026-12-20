use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Result, anyhow, bail};
use regex::Regex;

use crate::manifest::{self, KINDS, PLATFORMS, home, load_all, load_secret_store, tilde};
use crate::ops;
use crate::source::{self, git};

pub const GUIDE: &str = include_str!("../docs/manifest.md");
pub const RULES: &str = include_str!("../docs/rules.md");

const RULES_START: &str = "<!-- sloppy:start -->";
const RULES_END: &str = "<!-- sloppy:end -->";
const AGENT_FILES: [&str; 3] = [".claude/CLAUDE.md", ".codex/AGENTS.md", ".gemini/GEMINI.md"];

const HOOKS_DIR: &str = ".git/sloppy-hooks";
const HOOK_NAMES: [&str; 14] = [
    "applypatch-msg", "pre-applypatch", "post-applypatch", "pre-commit", "pre-merge-commit", "prepare-commit-msg",
    "commit-msg", "post-commit", "pre-rebase", "post-checkout", "post-merge", "pre-push", "post-rewrite", "pre-auto-gc",
];
const HOOK: &str = r#"#!/bin/sh
name=${0##*/}
if [ "$name" = pre-commit ]; then
    if ! command -v sloppy >/dev/null 2>&1; then
        echo "sloppy: not on PATH, skipping its pre-commit check" >&2
    elif ! sloppy hook --help >/dev/null 2>&1; then
        echo "sloppy: this sloppy is too old for the pre-commit check, skipping it" >&2
    else
        sloppy hook pre-commit || exit 1
    fi
fi
prev=$(git config --global --type=path --get core.hooksPath 2>/dev/null) || prev=
[ -n "$prev" ] || prev=$(git rev-parse --git-common-dir)/hooks
[ -x "$prev/$name" ] && exec "$prev/$name" "$@"
exit 0
"#;

fn quoted(text: &str) -> String {
    toml::Value::String(text.to_string()).to_string()
}

fn list(items: &[String]) -> String {
    format!("[{}]", items.iter().map(|i| quoted(i)).collect::<Vec<_>>().join(", "))
}

pub fn new(root: &Path, name: &str, kind: &str, summary: &str, tags: &[String], platforms: &[String]) -> Result<()> {
    if !Regex::new(r"^[a-z0-9][a-z0-9-]*$").unwrap().is_match(name) {
        bail!("entry names are lowercase letters, digits and dashes");
    }
    if !KINDS.contains(&kind) {
        bail!("kind is one of {}", KINDS.join(", "));
    }
    if let Some(p) = platforms.iter().find(|p| !PLATFORMS.contains(&p.as_str())) {
        bail!("unknown platform {p:?}: {}", PLATFORMS.join(", "));
    }
    let dir = root.join(name);
    if dir.exists() {
        bail!("{} already exists", tilde(&dir));
    }
    let mut manifest = format!("summary = {}\nkind = {}\n", quoted(summary), quoted(kind));
    if !platforms.is_empty() {
        manifest.push_str(&format!("platforms = {}\n", list(platforms)));
    }
    if !tags.is_empty() {
        manifest.push_str(&format!("tags = {}\n", list(tags)));
    }
    manifest.push_str("requires = []\n");
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("manifest.toml"), manifest)?;
    fs::write(dir.join("README.md"), format!("# {name}\n\n{summary}\n\n## Dependencies\n\n## Install\n\n```sh\nsloppy install {name}\n```\n"))?;
    let (entries, _) = load_all(root)?;
    fs::write(root.join("README.md"), ops::readme_with_table(root, &entries)?)?;
    println!("Created {}", tilde(&dir));
    println!("Next: describe what to install, check or run in {name}/manifest.toml (sloppy guide), fill in the README, then sloppy save");
    Ok(())
}

fn patterns() -> Vec<(&'static str, Regex)> {
    [
        ("private key", r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
        ("GitHub token", r"\b(gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{40,})"),
        ("GitLab token", r"\bglpat-[A-Za-z0-9_-]{20,}"),
        ("AWS access key", r"\b(AKIA|ASIA)[0-9A-Z]{16}\b"),
        ("Slack token", r"\bxox[abprs]-[A-Za-z0-9-]{10,}"),
        ("Google API key", r"\bAIza[0-9A-Za-z_-]{35}"),
        ("Anthropic key", r"\bsk-ant-[A-Za-z0-9_-]{20,}"),
        ("OpenAI key", r"\bsk-(proj-)?[A-Za-z0-9_-]{32,}"),
        ("Stripe key", r"\b[rs]k_live_[0-9A-Za-z]{20,}"),
    ].into_iter().map(|(name, re)| (name, Regex::new(re).unwrap())).collect()
}

fn known_secrets(root: &Path) -> Vec<(String, String)> {
    let mut known: Vec<(String, String)> = load_secret_store().into_iter().collect();
    if let Ok((entries, _)) = load_all(root) {
        for name in entries.iter().flat_map(|e| e.secrets.iter()).collect::<BTreeSet<_>>() {
            if let Ok(value) = std::env::var(name) {
                known.push((name.clone(), value));
            }
        }
    }
    known.retain(|(_, v)| v.len() >= 8);
    known
}

pub fn scan(root: &Path, files: &[(String, Vec<u8>)]) -> Vec<String> {
    let patterns = patterns();
    let known = known_secrets(root);
    let mut findings = Vec::new();
    for (path, data) in files {
        if data.contains(&0) {
            continue;
        }
        let text = String::from_utf8_lossy(data);
        for (n, line) in text.lines().enumerate() {
            for (name, value) in &known {
                if line.contains(value.as_str()) {
                    findings.push(format!("{path}:{}: the value of secret {name} (use [{name}] instead)", n + 1));
                }
            }
            for (name, re) in &patterns {
                if re.is_match(line) {
                    findings.push(format!("{path}:{}: looks like a {name}", n + 1));
                }
            }
        }
    }
    findings
}

fn git_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git").arg("-C").arg(root).args(args).stdin(Stdio::null()).output()?;
    if !output.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(output.stdout)
}

fn paths(root: &Path, args: &[&str]) -> Result<BTreeSet<String>> {
    Ok(git_bytes(root, args)?.split(|b| *b == 0).filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).to_string()).collect())
}

fn staged(root: &Path) -> Result<BTreeSet<String>> {
    paths(root, &["diff", "--cached", "--name-only", "-z", "--diff-filter=ACMR"])
}

fn problems(root: &Path, files: &[(String, Vec<u8>)]) -> Result<Vec<String>> {
    let mut problems = ops::check(root)?;
    problems.extend(scan(root, files));
    Ok(problems)
}

pub fn pre_commit(root: &Path) -> Result<i32> {
    let files: Vec<(String, Vec<u8>)> = staged(root)?.into_iter()
        .map(|p| git_bytes(root, &["show", &format!(":{p}")]).map(|data| (p, data)))
        .collect::<Result<_>>()?;
    let problems = problems(root, &files)?;
    if problems.is_empty() {
        return Ok(0);
    }
    eprintln!("sloppy: commit blocked");
    for p in &problems {
        eprintln!("  {p}");
    }
    Ok(1)
}

fn default_message(root: &Path, changed: &BTreeSet<String>) -> String {
    let names: BTreeSet<&str> = changed.iter()
        .filter_map(|p| p.split_once('/').map(|(dir, _)| dir))
        .filter(|dir| root.join(dir).join("manifest.toml").exists())
        .collect();
    if names.is_empty() {
        "Update the repo".into()
    } else {
        format!("Update {}", names.into_iter().collect::<Vec<_>>().join(", "))
    }
}

pub fn save(root: &Path, message: Option<String>, push: Option<bool>) -> Result<i32> {
    let (entries, _) = load_all(root)?;
    let readme = ops::readme_with_table(root, &entries)?;
    if fs::read_to_string(root.join("README.md")).ok().as_deref() != Some(readme.as_str()) {
        fs::write(root.join("README.md"), readme)?;
    }
    let mut changed = paths(root, &["ls-files", "-z", "--modified", "--others", "--exclude-standard"])?;
    changed.extend(staged(root)?);
    changed.retain(|p| root.join(p).is_file());
    let files: Vec<(String, Vec<u8>)> = changed.iter().map(|p| Ok((p.clone(), fs::read(root.join(p))?))).collect::<Result<_>>()?;
    let problems = problems(root, &files)?;
    if !problems.is_empty() {
        eprintln!("sloppy: not saved");
        for p in &problems {
            eprintln!("  {p}");
        }
        return Ok(1);
    }
    git(Some(root), &["add", "-A"])?;
    let all = paths(root, &["diff", "--cached", "--name-only", "-z"])?;
    if all.is_empty() {
        println!("Nothing to commit");
    } else {
        let message = message.unwrap_or_else(|| default_message(root, &all));
        let status = Command::new("git").arg("-C").arg(root).args(["commit", "-q", "-m", &message]).status()?;
        if !status.success() {
            bail!("git commit failed");
        }
        println!("Saved {} {message}", git(Some(root), &["rev-parse", "--short", "HEAD"])?);
    }
    let push = push.unwrap_or_else(|| source::load_config().ok().and_then(|c| c.auto_push).unwrap_or(false));
    if !push || git(Some(root), &["rev-parse", "-q", "--verify", "HEAD"]).is_err() {
        return Ok(0);
    }
    if git(Some(root), &["remote", "get-url", "origin"]).is_err() {
        println!("No origin remote, not pushed");
        return Ok(0);
    }
    if git(Some(root), &["rev-list", "--count", "@{u}..HEAD"]).is_ok_and(|n| n == "0") {
        return Ok(0);
    }
    let status = Command::new("git").arg("-C").arg(root).args(["push", "-q", "-u", "origin", "HEAD"]).status()?;
    if !status.success() {
        bail!("git push failed");
    }
    println!("Pushed");
    Ok(0)
}

pub fn install_hooks(root: &Path) -> Result<()> {
    let dir = root.join(HOOKS_DIR);
    fs::create_dir_all(&dir)?;
    for name in HOOK_NAMES {
        let path = dir.join(name);
        fs::write(&path, HOOK)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    }
    git(Some(root), &["config", "core.hooksPath", HOOKS_DIR])?;
    Ok(())
}

pub fn install_rules() -> Result<Vec<String>> {
    let block = format!("{RULES_START}\n{}{RULES_END}\n", RULES);
    let mut written = Vec::new();
    for rel in AGENT_FILES {
        let path = home().join(rel);
        if !path.parent().is_some_and(Path::exists) {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap_or_default();
        let updated = match (text.find(RULES_START), text.find(RULES_END)) {
            (Some(start), Some(end)) if end > start => {
                let rest = text[end + RULES_END.len()..].trim_start_matches('\n');
                format!("{}{block}{}{rest}", &text[..start], if rest.is_empty() { "" } else { "\n" })
            }
            _ if text.is_empty() => block.clone(),
            _ => format!("{}\n\n{block}", text.trim_end()),
        };
        if updated != text {
            fs::write(&path, updated)?;
            written.push(manifest::tilde(&path));
        }
    }
    if written.is_empty() && !AGENT_FILES.iter().any(|rel| home().join(rel).parent().is_some_and(Path::exists)) {
        return Err(anyhow!("no agent config folder found (~/.claude, ~/.codex, ~/.gemini): add `sloppy rules` to your agent's instructions by hand"));
    }
    Ok(written)
}
