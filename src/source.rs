use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::manifest::{cache_dir, config_dir, expand, tilde};

pub const MARKER: &str = "sloppy.toml";

#[derive(Clone, Debug)]
pub enum Origin {
    Local,
    Remote { url: String, sha: String, cached: bool },
}

#[derive(Clone, Debug)]
pub struct Repo {
    pub root: PathBuf,
    pub origin: Origin,
}

impl Repo {
    pub fn local(&self) -> bool {
        matches!(self.origin, Origin::Local)
    }

    pub fn describe(&self) -> String {
        match &self.origin {
            Origin::Local => format!("local {}", tilde(&self.root)),
            Origin::Remote { url, sha, cached } => {
                format!("{}@{}{}", short_url(url), &sha[..sha.len().min(7)], if *cached { " (cached, offline)" } else { "" })
            }
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_push: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_url: Option<String>,
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn load_config() -> Result<Config> {
    let path = config_path();
    match fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("reading {}", tilde(&path))),
        Err(_) => Ok(Config::default()),
    }
}

pub fn save_config(config: &Config) -> Result<()> {
    let path = config_path();
    fs::create_dir_all(config_dir())?;
    fs::write(&path, toml::to_string(config)?)?;
    Ok(())
}

pub struct Options {
    pub repo: Option<PathBuf>,
    pub remote: bool,
    pub git_ref: Option<String>,
    pub offline: bool,
}

pub fn is_repo_root(dir: &Path) -> bool {
    dir.join(MARKER).is_file()
}

fn find_repo() -> Option<PathBuf> {
    let mut dir = std::env::current_dir().ok()?;
    loop {
        if is_repo_root(&dir) {
            return Some(dir);
        }
        if !dir.pop() {
            return None;
        }
    }
}

pub fn resolve(opts: &Options) -> Result<Repo> {
    let config = load_config()?;
    let explicit = opts.repo.clone().or_else(|| std::env::var_os("SLOPPY_REPO").map(PathBuf::from));
    if let Some(root) = explicit {
        if !is_repo_root(&root) {
            bail!("{} is not a sloppy repo (no {MARKER})", root.display());
        }
        return Ok(Repo { root: crate::sys::canonical(&root)?, origin: Origin::Local });
    }
    if !opts.remote {
        if let Some(root) = find_repo() {
            return Ok(Repo { root, origin: Origin::Local });
        }
        if let Some(root) = config.repo.as_deref().map(expand).filter(|r| is_repo_root(r)) {
            return Ok(Repo { root: crate::sys::canonical(&root)?, origin: Origin::Local });
        }
    }
    let url = std::env::var("SLOPPY_REMOTE").ok().or(config.remote)
        .ok_or_else(|| anyhow!("no sloppy repo here and none configured: run `sloppy init`"))?;
    let git_ref = opts.git_ref.clone().or(config.git_ref).unwrap_or_else(|| "main".into());
    fetch(&url, &git_ref, opts.offline)
}

pub fn git(dir: Option<&Path>, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    if let Some(dir) = dir {
        cmd.arg("-C").arg(dir);
    }
    let output = cmd.args(args).env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null()).output()
        .map_err(|e| anyhow!("git is required ({e})"))?;
    if !output.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn short_url(url: &str) -> String {
    let url = url.trim_end_matches('/').trim_end_matches(".git");
    let url = url.split_once("://").map_or(url, |(_, rest)| rest);
    let url = url.rsplit_once('@').map_or(url, |(_, rest)| rest);
    if Regex::new(r"^[A-Za-z]:[/\\]").unwrap().is_match(url) {
        return url.to_string();
    }
    url.replacen(':', "/", 1)
}

fn cache_for(url: &str) -> PathBuf {
    let name: String = short_url(url).chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' }).collect();
    cache_dir().join("repos").join(name)
}

fn cached(dir: &Path, url: &str) -> Result<Repo> {
    let sha = git(Some(dir), &["rev-parse", "HEAD"]).map_err(|_| anyhow!("no cached copy of {} yet", short_url(url)))?;
    if !is_repo_root(dir) {
        bail!("{} is not a sloppy repo (no {MARKER})", short_url(url));
    }
    Ok(Repo { root: dir.to_path_buf(), origin: Origin::Remote { url: url.into(), sha, cached: true } })
}

fn fetch(url: &str, git_ref: &str, offline: bool) -> Result<Repo> {
    let dir = cache_for(url);
    if offline {
        return cached(&dir, url);
    }
    if !dir.join(".git").exists() {
        fs::create_dir_all(&dir)?;
        git(Some(&dir), &["init", "-q"])?;
    }
    if let Err(err) = git(Some(&dir), &["fetch", "-q", "--depth", "1", url, git_ref]) {
        let reason = err.to_string().lines().last().unwrap_or_default().to_string();
        return cached(&dir, url).map_err(|_| err).inspect(|r| {
            eprintln!("sloppy: fetching {git_ref} failed ({reason}), using {}", r.describe());
        });
    }
    if git(Some(&dir), &["cat-file", "-e", &format!("FETCH_HEAD:{MARKER}")]).is_err() {
        bail!("{} at {git_ref} is not a sloppy repo (no {MARKER})", short_url(url));
    }
    git(Some(&dir), &["reset", "-q", "--hard", "FETCH_HEAD"])?;
    git(Some(&dir), &["clean", "-qfdx"])?;
    let sha = git(Some(&dir), &["rev-parse", "HEAD"])?;
    if !is_repo_root(&dir) {
        bail!("{} is not a sloppy repo (no {MARKER})", short_url(url));
    }
    Ok(Repo { root: dir, origin: Origin::Remote { url: url.into(), sha, cached: false } })
}

fn scaffold(dir: &Path) -> Result<()> {
    let name = dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "sloppy".into());
    fs::write(dir.join(MARKER), "version = 1\n")?;
    let readme = format!(
        "# {name}\n\nThe services, configs and scripts my coding agents set up on my machines, recorded with sloppy. One folder per entry, each with a `manifest.toml` and a `README.md`.\n\n<!-- entries:start -->\n{}\n<!-- entries:end -->\n",
        crate::ops::readme_table(&[]),
    );
    fs::write(dir.join("README.md"), readme)?;
    Ok(())
}

fn empty(dir: &Path) -> bool {
    fs::read_dir(dir).map(|mut d| d.all(|e| e.is_ok_and(|e| e.file_name() == ".git"))).unwrap_or(true)
}

pub fn init(path: Option<PathBuf>, remote: Option<String>, git_ref: Option<String>, auto_push: bool) -> Result<()> {
    if auto_push && path.is_none() {
        bail!("--auto-push needs a folder: saving only works on a local repo");
    }
    let mut config = load_config()?;
    match path {
        Some(path) => {
            let path = expand(&path.to_string_lossy());
            if !path.exists() {
                match &remote {
                    Some(url) => {
                        git(None, &["clone", "-q", url, &path.to_string_lossy()])?;
                        println!("Cloned {} into {}", short_url(url), tilde(&path));
                    }
                    None => fs::create_dir_all(&path)?,
                }
            }
            if !path.join(".git").exists() {
                git(Some(&path), &["init", "-q"])?;
            }
            if !is_repo_root(&path) {
                if !empty(&path) {
                    bail!("{} already has files but no {MARKER}: pick an empty or new folder", tilde(&path));
                }
                scaffold(&path)?;
                println!("Created a sloppy repo in {}", tilde(&path));
            }
            let origin = git(Some(&path), &["remote", "get-url", "origin"]).ok();
            if let (Some(url), None) = (&remote, &origin) {
                git(Some(&path), &["remote", "add", "origin", url])?;
            }
            let path = crate::sys::canonical(&path)?;
            crate::workflow::install_hooks(&path)?;
            println!("Installed the pre-commit check (core.hooksPath = .git/sloppy-hooks, other hooks still run)");
            config.repo = Some(tilde(&path));
            config.remote = remote.or(origin);
        }
        None => {
            let Some(url) = remote else { bail!("give a folder for the repo, --url <git url> to only fetch it, or both") };
            let repo = fetch(&url, git_ref.as_deref().unwrap_or("main"), false)?;
            println!("Fetched {}", repo.describe());
            config.repo = None;
            config.remote = Some(url);
        }
    }
    if git_ref.is_some() {
        config.git_ref = git_ref;
    }
    if auto_push {
        config.auto_push = Some(true);
    }
    save_config(&config)?;
    println!("Wrote {}", tilde(&config_path()));
    println!("Agents learn the workflow from `sloppy rules`: `sloppy rules --install` adds it to Claude Code, Codex and Gemini CLI");
    Ok(())
}
