//! Studio settings saved on this computer: `<config dir>/gymia-render/settings.json`
//! (`%APPDATA%` on Windows, `$XDG_CONFIG_HOME` or `~/.config` elsewhere).
//! The API key is never sent back to the page, only whether one is saved and its last characters.

use anyhow::{Context, Result};
use std::path::PathBuf;

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anthropic_api_key: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Update {
    /// A new key; an empty string removes the saved one.
    pub anthropic_api_key: Option<String>,
}

fn config_dir() -> PathBuf {
    if cfg!(windows) {
        if let Some(d) = std::env::var_os("APPDATA") {
            return PathBuf::from(d);
        }
    }
    if let Some(d) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(d);
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).unwrap_or_default();
    PathBuf::from(home).join(".config")
}

pub fn path() -> PathBuf {
    config_dir().join("gymia-render").join("settings.json")
}

pub fn load() -> Settings {
    std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn save(s: &Settings) -> Result<()> {
    let p = path();
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    std::fs::write(&p, serde_json::to_vec_pretty(s)?).with_context(|| format!("write {}", p.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).ok();
    }
    Ok(())
}

impl Settings {
    pub fn apply(&mut self, u: Update) -> anyhow::Result<()> {
        if let Some(k) = u.anthropic_api_key {
            let k = k.trim().to_string();
            check_key(&k)?;
            self.anthropic_api_key = (!k.is_empty()).then_some(k);
        }
        Ok(())
    }

    /// What the page may see.
    pub fn public(&self) -> serde_json::Value {
        let hint = self.anthropic_api_key.as_deref().map(|k| {
            let tail: String = k.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
            format!("…{tail}")
        });
        serde_json::json!({
            "ai": cfg!(feature = "ai"),
            "hasKey": self.anthropic_api_key.is_some(),
            "keyHint": hint,
            // A saved key that is not an API key (saved before keys were checked).
            "keyProblem": self.anthropic_api_key.as_deref().and_then(|k| check_key(k).err()).map(|e| e.to_string()),
            "envKey": std::env::var_os("ANTHROPIC_API_KEY").is_some_and(|v| !v.is_empty()),
            "codemap": codemap_installed(),
        })
    }
}

/// Whether the codemap binary runs (any exit status; `--help` exits 2).
pub fn codemap_installed() -> bool {
    let bin = std::env::var("CODEMAP").unwrap_or_else(|_| "codemap".into());
    std::process::Command::new(bin)
        .arg("--help")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_key_removes_it_and_hint_hides_the_rest() {
        let mut s = Settings::default();
        s.apply(Update { anthropic_api_key: Some(" sk-ant-api03-123456789 ".into()) }).unwrap();
        assert_eq!(s.anthropic_api_key.as_deref(), Some("sk-ant-api03-123456789"));
        let p = s.public();
        assert_eq!(p["keyHint"], "…6789");
        assert!(p["keyProblem"].is_null());
        assert!(!p.to_string().contains("sk-ant-api03-1"));
        // A sign-in token is refused and the saved key is kept.
        assert!(s.apply(Update { anthropic_api_key: Some("sk-ant-usr01-x".into()) }).is_err());
        assert_eq!(s.anthropic_api_key.as_deref(), Some("sk-ant-api03-123456789"));
        s.apply(Update { anthropic_api_key: Some("".into()) }).unwrap();
        assert!(s.anthropic_api_key.is_none());
        s.apply(Update { anthropic_api_key: None }).unwrap();
        assert!(s.anthropic_api_key.is_none());
    }
}

/// Refuse things that are not Anthropic API keys, with a message saying what to paste.
/// (Claude sign-in tokens such as `sk-ant-usr…` or `sk-ant-oat…` fail with "401 invalid x-api-key".)
fn check_key(k: &str) -> anyhow::Result<()> {
    if k.is_empty() || k.starts_with("sk-ant-api") {
        return Ok(());
    }
    if k.starts_with("sk-ant-") {
        anyhow::bail!("This is a Claude sign-in token, not an API key. Create an API key in the Claude Console (console.anthropic.com → API Keys); it starts with sk-ant-api.");
    }
    anyhow::bail!("This doesn't look like an Anthropic API key. API keys start with sk-ant-api; create one in the Claude Console (console.anthropic.com → API Keys).");
}

#[cfg(test)]
mod key_tests {
    use super::check_key;

    #[test]
    fn only_api_keys_pass() {
        assert!(check_key("").is_ok());
        assert!(check_key("sk-ant-api03-abc").is_ok());
        assert!(check_key("sk-ant-usr01-abc").unwrap_err().to_string().contains("sign-in token"));
        assert!(check_key("sk-ant-oat01-abc").is_err());
        assert!(check_key("hello").is_err());
    }
}
