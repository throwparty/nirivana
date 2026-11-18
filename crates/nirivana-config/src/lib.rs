//! Daemon, restore, and preset configuration (TOML at
//! `$XDG_CONFIG_HOME/nirivana/config.toml`).
//!
//! The `[applications]` map routes app_ids to launch commands, restore
//! policies, and launch environments. Application entries take precedence over
//! executable paths inferred from `/proc/<pid>/exe` (FR-005, AC-005).
//! Interpreter-wrapped executables are the documented case for overrides
//! (EC-007). `[[presets]]` entries describe named-workspace layouts that can be
//! applied on demand. Unknown keys are tolerated for forward compatibility.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::PathBuf;

use serde::Deserialize;

/// How an application's windows are restored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Policy {
    /// Launch once and place every recorded window.
    #[default]
    Single,
    /// Let the application restore itself: launch only when not already
    /// running, and never place its windows.
    Session,
    /// Launch once per recorded window and place the window each launch
    /// produces.
    PerWindow,
    /// Do not launch or place anything for this application.
    Ignore,
}

/// A configured application.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ApplicationConfig {
    /// The command, as an argv array. No shell interpretation or whitespace
    /// splitting is performed. Optional: when omitted, restore falls back to
    /// the executable inferred from the recorded process.
    #[serde(default)]
    pub command: Option<Vec<String>>,
    /// How restore handles this application's windows.
    #[serde(default)]
    pub policy: Policy,
    /// Working directory for launches.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Extra environment variables for launches.
    #[serde(default)]
    pub env: HashMap<String, String>,
}

/// A named-workspace preset.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Preset {
    /// Unique preset name, used by `nirivana apply`.
    pub name: String,
    /// Target Niri workspace name.
    pub workspace: String,
    /// Optional output to place the workspace on.
    #[serde(default)]
    pub output: Option<String>,
    /// Optional 1-based workspace position on its output.
    #[serde(default)]
    pub index: Option<u8>,
    /// Windows to open, in order.
    #[serde(default)]
    pub windows: Vec<PresetWindow>,
}

/// One window a preset opens.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PresetWindow {
    /// The command, as an argv array. `{variable}` placeholders are substituted
    /// from `nirivana apply --var`.
    pub command: Vec<String>,
    /// app_id used for `policy = "session"` detection and as a fallback when
    /// matching the launched process to its window.
    #[serde(default)]
    pub app_id: Option<String>,
    /// How this entry is launched. Defaults to `single`.
    #[serde(default)]
    pub policy: Policy,
    /// Working directory, after `{variable}` substitution.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Environment variables, after `{variable}` substitution.
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Optional window size as a fraction of the output's working area.
    #[serde(default)]
    pub size: Option<(f64, f64)>,
}

/// The configuration file contents.
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    /// Per-app_id launch policy and command overrides.
    #[serde(default)]
    pub applications: HashMap<String, ApplicationConfig>,
    /// Named-workspace presets.
    #[serde(default)]
    pub presets: Vec<Preset>,
    /// How long restore waits for an application's recorded windows before
    /// abandoning it and continuing (FR-009, EC-005).
    #[serde(default = "default_restore_timeout")]
    pub restore_timeout_secs: u64,
    /// Minimum time between daemon snapshot writes (FR-003). Only models whose
    /// state changed since the previous interval produce a write.
    #[serde(default = "default_snapshot_interval")]
    pub snapshot_interval_secs: u64,
}

/// Default restore per-application placement timeout: 30 seconds.
fn default_restore_timeout() -> u64 {
    30
}

/// Default minimum interval between daemon snapshot writes: 5 minutes.
fn default_snapshot_interval() -> u64 {
    300
}

impl Default for Config {
    fn default() -> Self {
        Self {
            applications: HashMap::new(),
            presets: Vec::new(),
            restore_timeout_secs: default_restore_timeout(),
            snapshot_interval_secs: default_snapshot_interval(),
        }
    }
}

impl Config {
    /// The configuration for `app_id`, if any.
    pub fn application(&self, app_id: &str) -> Option<&ApplicationConfig> {
        self.applications.get(app_id)
    }

    /// The preset with `name`, if any.
    pub fn preset(&self, name: &str) -> Option<&Preset> {
        self.presets.iter().find(|preset| preset.name == name)
    }

    /// All preset names, in file order.
    pub fn preset_names(&self) -> impl Iterator<Item = &str> {
        self.presets.iter().map(|preset| preset.name.as_str())
    }
}

/// Substitute `{variable}` placeholders in `template`.
///
/// A placeholder is the text between the first `{` and the next `}`. Unknown
/// variables are an error so a typo cannot silently launch the wrong command.
/// Braces without a closing `}` are left literal.
pub fn substitute(
    template: &str,
    vars: &HashMap<String, String>,
) -> Result<String, SubstitutionError> {
    let mut output = String::with_capacity(template.len());
    let mut rest = template;

    while let Some(start) = rest.find('{') {
        output.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            output.push_str(&rest[start..]);
            return Ok(output);
        };
        let key = &after[..end];
        if key.is_empty() || key.contains('{') {
            output.push('{');
            rest = after;
            continue;
        }
        let Some(value) = vars.get(key) else {
            return Err(SubstitutionError {
                variable: key.to_string(),
            });
        };
        output.push_str(value);
        rest = &after[end + 1..];
    }

    output.push_str(rest);
    Ok(output)
}

/// A `{variable}` had no supplied value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubstitutionError {
    /// The missing variable name.
    pub variable: String,
}

impl fmt::Display for SubstitutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "no value supplied for {{{}}}", self.variable)
    }
}

impl std::error::Error for SubstitutionError {}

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

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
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

    fn load_str(tag: &str, text: &str) -> Result<Config, Error> {
        let path = tmp_path(tag);
        fs::write(&path, text).unwrap();
        let result = load(&path);
        fs::remove_file(&path).unwrap();
        result
    }

    #[test]
    fn parses_rich_application_config() {
        let config = load_str(
            "apps",
            r#"
[applications."com.mitchellh.ghostty"]
command = ["ghostty", "--working-directory", "/tmp"]
policy = "per-window"
cwd = "/home/user"
[applications."com.mitchellh.ghostty".env]
FOO = "bar"
"#,
        )
        .unwrap();

        let app = config.application("com.mitchellh.ghostty").unwrap();
        assert_eq!(
            app.command.clone().unwrap(),
            ["ghostty", "--working-directory", "/tmp"]
        );
        assert_eq!(app.policy, Policy::PerWindow);
        assert_eq!(app.cwd.as_deref(), Some("/home/user"));
        assert_eq!(app.env["FOO"], "bar");
        assert_eq!(config.application("ghostty"), None);
    }

    #[test]
    fn application_policy_defaults_to_single() {
        let config = load_str(
            "policy-default",
            "[applications.ghostty]\ncommand = [\"ghostty\"]\n",
        )
        .unwrap();

        assert_eq!(
            config.application("ghostty").unwrap().policy,
            Policy::Single
        );
    }

    #[test]
    fn application_command_is_optional() {
        let config = load_str(
            "policy-only",
            "[applications.ghostty]\npolicy = \"per-window\"\n",
        )
        .unwrap();

        let app = config.application("ghostty").unwrap();
        assert_eq!(app.command, None);
        assert_eq!(app.policy, Policy::PerWindow);
    }

    #[test]
    fn legacy_string_application_is_rejected() {
        let err = load_str(
            "legacy-string",
            "[applications]\ngateway = \"gateway -x\"\n",
        )
        .unwrap_err();

        assert!(matches!(err, Error::Toml(_)));
    }

    #[test]
    fn parses_presets_in_order() {
        let config = load_str(
            "presets",
            r#"
[[presets]]
name = "agentkit"
workspace = "agentkit"
output = "eDP-1"
index = 2

[[presets.windows]]
command = ["ghostty", "--working-directory", "{root}"]
cwd = "{root}"
size = [0.5, 0.5]

[[presets.windows]]
command = ["zed", "{root}"]

[[presets]]
name = "docs"
workspace = "docs"

[[presets.windows]]
command = ["firefox", "--new-window", "{url}"]
policy = "session"
app_id = "firefox"
"#,
        )
        .unwrap();

        assert_eq!(
            config.preset_names().collect::<Vec<_>>(),
            vec!["agentkit", "docs"]
        );
        let preset = config.preset("agentkit").unwrap();
        assert_eq!(preset.workspace, "agentkit");
        assert_eq!(preset.output.as_deref(), Some("eDP-1"));
        assert_eq!(preset.index, Some(2));
        assert_eq!(preset.windows.len(), 2);
        assert_eq!(preset.windows[0].size, Some((0.5, 0.5)));
        assert_eq!(preset.windows[0].cwd.as_deref(), Some("{root}"));

        let docs = config.preset("docs").unwrap();
        assert_eq!(docs.index, None);
        assert_eq!(docs.windows[0].policy, Policy::Session);
        assert_eq!(docs.windows[0].app_id.as_deref(), Some("firefox"));
    }

    #[test]
    fn substitutes_known_variables() {
        let vars = HashMap::from([
            ("root".to_string(), "/home/user/Code/project".to_string()),
            ("url".to_string(), "https://example.test".to_string()),
        ]);

        assert_eq!(
            substitute("{root}/src", &vars).unwrap(),
            "/home/user/Code/project/src"
        );
        assert_eq!(
            substitute("open {url} then {root}", &vars).unwrap(),
            "open https://example.test then /home/user/Code/project"
        );
        assert_eq!(
            substitute("no placeholders", &vars).unwrap(),
            "no placeholders"
        );
    }

    #[test]
    fn missing_variable_is_an_error() {
        let err = substitute("{missing}", &HashMap::new()).unwrap_err();
        assert_eq!(err.variable, "missing");
    }

    #[test]
    fn missing_file_yields_default_config() {
        let path = tmp_path("missing");

        let config = load(&path).unwrap();

        assert!(config.applications.is_empty());
        assert!(config.presets.is_empty());
    }

    #[test]
    fn unknown_keys_are_tolerated() {
        let config = load_str(
            "unknown",
            "[applications.gateway]\ncommand = [\"gateway\", \"-x\"]\n\n[future]\nthing = 1\n",
        )
        .unwrap();

        assert_eq!(
            config
                .application("gateway")
                .unwrap()
                .command
                .clone()
                .unwrap(),
            ["gateway", "-x"]
        );
    }

    #[test]
    fn file_without_applications_yields_no_overrides() {
        let config = load_str("bare", "future_field = \"hello\"\n").unwrap();

        assert!(config.applications.is_empty());
    }

    #[test]
    fn malformed_toml_is_an_error() {
        let err = load_str("bad", "[applications\n").unwrap_err();
        assert!(matches!(err, Error::Toml(_)));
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
    fn snapshot_interval_and_timeout_default_when_absent() {
        let config = load_str("interval", "future = true\n").unwrap();

        assert_eq!(config.restore_timeout_secs, 30);
        assert_eq!(config.snapshot_interval_secs, 300);
    }

    #[test]
    fn snapshot_interval_is_parsed_when_present() {
        let config = load_str("interval-custom", "snapshot_interval_secs = 60\n").unwrap();

        assert_eq!(config.snapshot_interval_secs, 60);
        assert_eq!(config.restore_timeout_secs, 30);
    }

    #[test]
    fn config_serializes_with_serde_defaults() {
        let config = Config::default();
        assert!(config.applications.is_empty());
        assert!(config.presets.is_empty());
        let _ = Path::new("/tmp");
    }
}
