//! Settings, a TOML file that is created with comments on first use, and file locations.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
};
use toml_edit::{DocumentMut, value};

pub const DEFAULT: &str = include_str!("default_config.toml");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub hotkey: String,
    pub tree: bool,
    pub folders: Vec<String>,
    pub skip: Vec<String>,
    pub hidden: bool,
    pub max_file_mb: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey: "ctrl+shift+f".into(),
            tree: false,
            folders: vec!["~".into(), "/Applications".into(), "~/Library/Mobile Documents/com~apple~CloudDocs".into()],
            skip: vec!["~/Library".into(), "node_modules".into(), "__pycache__".into()],
            hidden: false,
            max_file_mb: 5,
        }
    }
}

pub fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?))
}

pub fn expand(path: &str) -> Result<PathBuf> {
    Ok(match path.strip_prefix("~/") {
        Some(rest) => home()?.join(rest),
        None if path == "~" => home()?,
        None => path.into(),
    })
}

/// A path with `~` for the home folder, as the settings hold it.
pub fn tilde(path: &str) -> String {
    static HOME: std::sync::LazyLock<Option<String>> = std::sync::LazyLock::new(|| home().ok()?.to_str().map(String::from));
    match HOME.as_deref().and_then(|h| path.strip_prefix(h)) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
        _ => path.into(),
    }
}

/// A path as people read it.
pub fn short(path: &str) -> String {
    let path = tilde(path);
    match path.strip_prefix("~/Library/Mobile Documents/com~apple~CloudDocs") {
        Some(rest) => format!("iCloud Drive{rest}"),
        None => path,
    }
}

/// Fnd's folder, which only the user can open. `FND_DIR` replaces it.
pub fn data_dir() -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let dir = match std::env::var_os("FND_DIR") {
        Some(d) => d.into(),
        None => home()?.join("Library/Application Support/Fnd"),
    };
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

/// The path of the settings file, which is created if it is missing.
pub fn path() -> Result<PathBuf> {
    let path = data_dir()?.join("config.toml");
    if !path.exists() {
        std::fs::write(&path, DEFAULT)?;
    }
    Ok(path)
}

/// Every setting with its current value, in the order of the shipped file.
pub fn table(c: &Config) -> toml::Table {
    toml::Table::try_from(c).expect("settings are plain values")
}

pub fn get(c: &Config, key: &str) -> Result<toml::Value> {
    table(c).get(key).cloned().with_context(|| format!("there is no setting named {key:?}"))
}

/// Changes one setting in the file and keeps its comments. Lists take any number of values.
pub fn set(key: &str, values: &[String]) -> Result<()> {
    // Follows a link, for people who keep their settings in another folder.
    let path = std::fs::canonicalize(path()?)?;
    let mut doc: DocumentMut = std::fs::read_to_string(&path)?.parse().with_context(|| format!("cannot read {}", path.display()))?;
    set_in(&mut doc, key, values)?;
    let text = doc.to_string();
    toml::from_str::<Config>(&text)?.check()?;
    let tmp = path.with_extension("toml.new");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn set_in(doc: &mut DocumentMut, key: &str, values: &[String]) -> Result<()> {
    let one = || match values {
        [v] => Ok(v.trim()),
        _ => bail!("{key} takes one value"),
    };
    // The built-in default shows which type a setting has.
    let mut new = match get(&Config::default(), key)? {
        toml::Value::Boolean(_) => value(match one()?.to_lowercase().as_str() {
            "true" | "on" | "yes" => true,
            "false" | "off" | "no" => false,
            _ => bail!("{key} is either on or off"),
        }),
        toml::Value::Integer(_) => value(i64::from(one()?.parse::<u32>().with_context(|| format!("{key} is a whole number"))?)),
        toml::Value::Array(_) => value(values.iter().map(String::as_str).collect::<toml_edit::Array>()),
        _ => value(one()?),
    };
    match doc.get_mut(key) {
        Some(old) => {
            if let (Some(o), Some(n)) = (old.as_value(), new.as_value_mut()) {
                *n.decor_mut() = o.decor().clone();
            }
            // In place, because inserting again would drop the comment above the key.
            *old = new;
        }
        None => drop(doc.insert(key, new)),
    }
    Ok(())
}

/// Replaces the file with the defaults and returns where the old one was saved.
pub fn reset() -> Result<PathBuf> {
    let path = path()?;
    let old = path.with_extension("toml.old");
    std::fs::copy(&path, &old)?;
    std::fs::write(std::fs::canonicalize(&path)?, DEFAULT)?;
    Ok(old)
}

impl Config {
    pub fn load() -> Result<Config> {
        let path = path()?;
        toml::from_str(&std::fs::read_to_string(&path)?).with_context(|| format!("cannot read {}", path.display()))
    }

    /// The settings, or the defaults and what is wrong if the file cannot be used.
    pub fn load_or_default() -> (Config, Option<String>) {
        match Config::load() {
            Ok(c) => (c, None),
            Err(e) => (Config::default(), Some(format!("Using default settings: {e:#}"))),
        }
    }

    /// Catches values that are valid TOML but would break something.
    fn check(&self) -> Result<()> {
        use global_hotkey::hotkey::HotKey;
        self.hotkey.parse::<HotKey>().with_context(|| format!("{:?} is not a hotkey; write it like ctrl+shift+f", self.hotkey))?;
        if self.max_file_mb == 0 || self.max_file_mb > 1000 {
            bail!("max_file_mb is between 1 and 1000");
        }
        if self.folders.is_empty() {
            bail!("at least one folder has to be searched");
        }
        if self.folders.iter().chain(&self.skip).any(|f| f.trim().is_empty()) {
            bail!("a folder needs a name");
        }
        if let Some(f) = self.folders.iter().find(|f| !f.starts_with(['/', '~'])) {
            bail!("{f:?} is not a full path; start it with / or ~");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_file_matches_built_in_defaults() {
        assert_eq!(toml::from_str::<Config>(DEFAULT).unwrap(), Config::default());
        assert!(toml::from_str::<Config>("hiden = true").is_err());
    }

    fn with(key: &str, v: &[&str]) -> Result<(String, Config)> {
        let mut doc: DocumentMut = DEFAULT.parse()?;
        set_in(&mut doc, key, &v.iter().map(|s| s.to_string()).collect::<Vec<_>>())?;
        let c: Config = toml::from_str(&doc.to_string())?;
        c.check()?;
        Ok((doc.to_string(), c))
    }

    #[test]
    fn changes_one_setting_and_keeps_comments() {
        let (text, c) = with("skip", &["a", "~/b"]).unwrap();
        assert_eq!(c.skip, ["a", "~/b"]);
        assert_eq!(text.lines().count(), DEFAULT.lines().count());
        assert!(with("tree", &["on"]).unwrap().1.tree);
        assert!(with("skip", &[]).unwrap().1.skip.is_empty());
    }

    #[test]
    fn refuses_bad_values() {
        for (k, v) in [("max_file_mb", "0"), ("max_file_mb", "x"), ("tree", "maybe"), ("nope", "1"), ("hotkey", "ctrl+nope"), ("folders", "Documents"), ("skip", "")] {
            assert!(with(k, &[v]).is_err(), "{k} = {v}");
        }
        assert!(with("folders", &[]).is_err());
    }

    #[test]
    fn paths_are_short() {
        let home = home().unwrap();
        let home = home.to_str().unwrap();
        assert_eq!(short(&format!("{home}/a")), "~/a");
        assert_eq!(short(&format!("{home}s/a")), format!("{home}s/a"));
        assert_eq!(short(&format!("{home}/Library/Mobile Documents/com~apple~CloudDocs/a")), "iCloud Drive/a");
    }
}
