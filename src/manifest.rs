use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use serde::Deserialize;

pub const KINDS: [&str; 3] = ["service", "config", "script"];
pub const PLATFORMS: [&str; 3] = ["linux", "macos", "windows"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    #[serde(default)]
    summary: String,
    #[serde(default)]
    kind: String,
    #[serde(default = "default_platforms")]
    platforms: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    requires: Vec<String>,
    #[serde(default)]
    secrets: Vec<String>,
    #[serde(default)]
    files: Vec<RawFile>,
    #[serde(default)]
    enable: Vec<String>,
    #[serde(default)]
    enable_system: Vec<String>,
    #[serde(default = "yes")]
    enable_now: bool,
    #[serde(default)]
    post_install: Vec<String>,
    #[serde(default)]
    pre_uninstall: Vec<String>,
    #[serde(default)]
    post_uninstall: Vec<String>,
    install: Option<String>,
    uninstall: Option<String>,
    status: Option<String>,
    #[serde(default)]
    note: String,
    #[serde(default)]
    commands: Vec<Command>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    src: String,
    dest: String,
    mode: Option<String>,
    #[serde(default)]
    link: bool,
    #[serde(default = "yes")]
    compare: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub name: String,
    #[serde(default)]
    pub summary: String,
    pub run: String,
    #[serde(default)]
    pub params: Vec<Param>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Param {
    pub name: String,
    #[serde(default)]
    pub help: String,
    pub default: Option<String>,
    #[serde(default)]
    pub required: bool,
    pub flag: Option<String>,
    pub option: Option<String>,
    #[serde(default)]
    pub multiple: bool,
}

fn default_platforms() -> Vec<String> {
    vec!["linux".into()]
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug)]
pub struct FileSpec {
    pub src: PathBuf,
    pub rel: String,
    pub dest: PathBuf,
    pub mode: Option<u32>,
    pub link: bool,
    pub compare: bool,
}

impl FileSpec {
    pub fn system(&self) -> bool {
        !self.dest.starts_with(home())
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub dir: PathBuf,
    pub summary: String,
    pub kind: String,
    pub platforms: Vec<String>,
    pub tags: Vec<String>,
    pub requires: Vec<String>,
    pub secrets: Vec<String>,
    pub files: Vec<FileSpec>,
    pub enable: Vec<String>,
    pub enable_system: Vec<String>,
    pub enable_now: bool,
    pub post_install: Vec<String>,
    pub pre_uninstall: Vec<String>,
    pub post_uninstall: Vec<String>,
    pub install_cmd: Option<String>,
    pub uninstall_cmd: Option<String>,
    pub status_cmd: Option<String>,
    pub note: String,
    pub commands: Vec<Command>,
}

impl Entry {
    pub fn supported(&self) -> bool {
        self.platforms.iter().any(|p| p == platform())
    }

    pub fn declarative(&self) -> bool {
        !self.files.is_empty() || !self.enable.is_empty() || !self.enable_system.is_empty()
    }

    pub fn installable(&self) -> bool {
        self.install_cmd.is_some() || self.declarative()
    }

    pub fn uninstallable(&self) -> bool {
        if self.install_cmd.is_some() { self.uninstall_cmd.is_some() } else { self.declarative() }
    }

    pub fn units(&self) -> Vec<(String, bool)> {
        self.enable.iter().map(|u| (u.clone(), true))
            .chain(self.enable_system.iter().map(|u| (u.clone(), false)))
            .collect()
    }

    pub fn command(&self, name: &str) -> Result<&Command> {
        self.commands.iter().find(|c| c.name == name)
            .ok_or_else(|| anyhow!("{} has no command {name:?}", self.name))
    }
}

pub fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn tilde(path: &Path) -> String {
    let home = home();
    let shown = match path.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    };
    if cfg!(windows) { shown.replace('/', "\\") } else { shown }
}

pub fn expand(path: &str) -> PathBuf {
    let path = if path == "~" {
        home().display().to_string()
    } else if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\").filter(|_| cfg!(windows))) {
        format!("{}/{rest}", home().display())
    } else {
        path.to_string()
    };
    let vars = Regex::new(if cfg!(windows) { r"\$\{(\w+)\}|\$(\w+)|%(\w+)%" } else { r"\$\{(\w+)\}|\$(\w+)" }).unwrap();
    let expanded = vars.replace_all(&path, |c: &regex::Captures| {
        let name = c.get(1).or_else(|| c.get(2)).or_else(|| c.get(3)).unwrap().as_str();
        std::env::var(name).unwrap_or_else(|_| c[0].to_string())
    });
    PathBuf::from(expanded.into_owned())
}

pub fn entry_dirs(root: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(root)
        .with_context(|| format!("reading {}", root.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir() && !p.file_name().unwrap().to_string_lossy().starts_with('.'))
        .collect();
    dirs.sort();
    Ok(dirs)
}

pub fn load_entry(dir: &Path) -> Result<Entry> {
    let name = dir.file_name().unwrap().to_string_lossy().to_string();
    let path = dir.join("manifest.toml");
    let text = fs::read_to_string(&path).map_err(|_| anyhow!("{name}: no manifest.toml"))?;
    let raw: RawManifest = toml::from_str(&text).map_err(|e| anyhow!("{name}/manifest.toml: {}", e.message()))?;
    let mut files = Vec::new();
    for f in raw.files {
        let src = dir.join(&f.src);
        let mut dest = expand(&f.dest);
        if f.dest.ends_with('/') {
            dest = dest.join(src.file_name().unwrap());
        }
        let mode = match f.mode {
            Some(m) => Some(u32::from_str_radix(&m, 8).map_err(|_| anyhow!("{name}: bad mode {m:?}"))?),
            None => None,
        };
        files.push(FileSpec { src, rel: f.src, dest, mode, link: f.link, compare: f.compare });
    }
    Ok(Entry {
        name,
        dir: dir.to_path_buf(),
        summary: raw.summary,
        kind: raw.kind,
        platforms: raw.platforms,
        tags: raw.tags,
        requires: raw.requires,
        secrets: raw.secrets,
        files,
        enable: raw.enable,
        enable_system: raw.enable_system,
        enable_now: raw.enable_now,
        post_install: raw.post_install,
        pre_uninstall: raw.pre_uninstall,
        post_uninstall: raw.post_uninstall,
        install_cmd: raw.install,
        uninstall_cmd: raw.uninstall,
        status_cmd: raw.status,
        note: raw.note.trim().to_string(),
        commands: raw.commands,
    })
}

pub fn load_all(root: &Path) -> Result<(Vec<Entry>, Vec<String>)> {
    let mut entries = Vec::new();
    let mut errors = Vec::new();
    for dir in entry_dirs(root)? {
        if !dir.join("manifest.toml").exists() {
            continue;
        }
        match load_entry(&dir) {
            Ok(e) => entries.push(e),
            Err(e) => errors.push(e.to_string()),
        }
    }
    Ok((entries, errors))
}

pub fn find(root: &Path, name: &str) -> Result<Entry> {
    let name = name.trim_end_matches('/');
    let dir = root.join(name);
    if !dir.join("manifest.toml").exists() {
        let similar: Vec<String> = entry_dirs(root)?.iter()
            .map(|d| d.file_name().unwrap().to_string_lossy().to_string())
            .filter(|d| d.contains(name))
            .collect();
        if similar.is_empty() {
            bail!("no entry named {name:?}");
        }
        bail!("no entry named {name:?} (did you mean: {})", similar.join(", "));
    }
    load_entry(&dir)
}

pub fn load_secret_store() -> HashMap<String, String> {
    let path = config_dir().join("secrets.toml");
    let Ok(text) = fs::read_to_string(path) else { return HashMap::new() };
    let Ok(table) = text.parse::<toml::Table>() else { return HashMap::new() };
    table.into_iter().map(|(k, v)| (k, v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))).collect()
}

pub fn config_dir() -> PathBuf {
    let windows = std::env::var_os("APPDATA").filter(|_| cfg!(windows));
    std::env::var_os("XDG_CONFIG_HOME").or(windows).map(PathBuf::from).unwrap_or_else(|| home().join(".config")).join("sloppy")
}

pub fn cache_dir() -> PathBuf {
    let windows = std::env::var_os("LOCALAPPDATA").filter(|_| cfg!(windows));
    std::env::var_os("XDG_CACHE_HOME").or(windows).map(PathBuf::from).unwrap_or_else(|| home().join(".cache")).join("sloppy")
}
