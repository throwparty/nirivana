//! Daemon and restore configuration (TOML at
//! `$XDG_CONFIG_HOME/nirivana/config.toml`).
//!
//! The `[applications]` map routes app_ids to custom launch commands that take
//! precedence over executable paths inferred from `/proc/<pid>/exe` (FR-005,
//! AC-005). Interpreter-wrapped executables are the documented case for
//! overrides (EC-007). Unknown keys are tolerated for forward compatibility.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::PathBuf;

use serde::Deserialize;

/// The configuration file contents.
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    /// Per-app_id launch command overrides.
    ///
    /// Empty when not configured, so parsing a file without `[applications]`
    /// yields a no-op config.
    #[serde(default)]
    pub applications: HashMap<String, String>,
    /// How long restore waits for an application's recorded windows before
    /// abandoning it and continuing (FR-009, EC-005).
    #[serde(default = "default_restore_timeout")]
    pub restore_timeout_secs: u64,
}

/// Default restore per-application placement timeout: 30 seconds.
fn default_restore_timeout() -> u64 {
    30
}

impl Default for Config {
    fn default() -> Self {
        Self {
            applications: HashMap::new(),
            restore_timeout_secs: default_restore_timeout(),
        }
    }
}

impl Config {
    /// The configured override for `app_id`, if any.
    pub fn override_for(&self, app_id: &str) -> Option<&str> {
        self.applications.get(app_id).map(String::as_str)
    }
}

/// Error type for config load.
#[derive(Debug)]
pub enum Error {
    /// Underlying IO failure (other than a missing file, which is a default
    /// config).
    Io(io::Error),
    /// TOML parse failure.
    Toml(toml::de::Error),
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<toml::de::Error> for Error {
    fn from(e: toml::de::Error) -> Self {
        Error::Toml(e)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Toml(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

/// The default config path: `$XDG_CONFIG_HOME/nirivana/config.toml`.
pub fn default_path() -> PathBuf {
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").unwrap_or_default();
            PathBuf::from(home).join(".config")
        });
    dir.join("nirivana/config.toml")
}

/// Load the config at `path`, treating a missing file as the default (empty)
/// config.
pub fn load(path: impl AsRef<std::path::Path>) -> Result<Config, Error> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(toml::from_str(&text)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn tmp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "nirivana-config-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn parses_applications_overrides() {
        let path = tmp_path("parse");
        fs::write(
            &path,
            "[applications]\ngateway = \"gateway -x\"\nfirefox = \"firefox --class office\"\n",
        )
        .unwrap();

        let config = load(&path).unwrap();

        assert_eq!(config.override_for("gateway"), Some("gateway -x"));
        assert_eq!(
            config.override_for("firefox"),
            Some("firefox --class office")
        );
        assert_eq!(config.override_for("ghostty"), None);
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn missing_file_yields_default_config() {
        let path = tmp_path("missing");

        let config = load(&path).unwrap();

        assert!(config.applications.is_empty());
    }

    #[test]
    fn unknown_keys_are_tolerated() {
        let path = tmp_path("unknown");
        fs::write(
            &path,
            "[applications]\ngateway = \"gateway -x\"\n\n[future]\nthing = 1\n",
        )
        .unwrap();

        let config = load(&path).unwrap();

        assert_eq!(config.override_for("gateway"), Some("gateway -x"));
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn file_without_applications_yields_no_overrides() {
        let path = tmp_path("bare");
        fs::write(&path, "future_field = \"hello\"\n").unwrap();

        let config = load(&path).unwrap();

        assert!(config.applications.is_empty());
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn malformed_toml_is_an_error() {
        let path = tmp_path("bad");
        fs::write(&path, "[applications\n").unwrap();

        let err = load(&path).unwrap_err();
        assert!(matches!(err, Error::Toml(_)));
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn default_path_uses_xdg_config_home() {
        let dir = tmp_path("xdg");
        fs::create_dir_all(&dir).unwrap();
        std::env::set_var("XDG_CONFIG_HOME", &dir);

        assert_eq!(default_path(), dir.join("nirivana/config.toml"));

        std::env::remove_var("XDG_CONFIG_HOME");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn config_serializes_with_serde_defaults() {
        let config = Config::default();
        assert!(config.applications.is_empty());
        let _ = Path::new("/tmp");
    }
}
