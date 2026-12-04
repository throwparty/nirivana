//! Apply a named-workspace preset from the config.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use nirivana_config::{substitute, Config, Policy, PresetWindow};
use nirivana_ipc::niri_ipc::{Action, Request, Response, Window, Workspace};
use nirivana_ipc::IpcClient;

use crate::{
    by_id, fetch_workspaces, spawn_and_distribute, Error, Launch, LaunchOutcome, LaunchReport,
    Placement, ProcessTree, SpawnSpec, Spawner,
};

/// The outcome of applying a preset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyReport {
    /// The preset name.
    pub preset: String,
    /// The resolved workspace name.
    pub workspace: String,
    /// The live workspace id.
    pub workspace_id: u64,
    /// Per-window outcomes, in preset order.
    pub launches: Vec<LaunchReport>,
}

/// Apply `preset_name` to its workspace.
///
/// Create the workspace by name if it does not exist. Move it to the configured
/// output and position it at `index` when given. Launch each preset window once.
/// Skip `session` windows when the app is already running, and always skip
/// `ignore` windows. When `focus` is true, focus the target workspace after all
/// launch attempts finish.
#[allow(clippy::too_many_arguments)]
pub fn apply_preset(
    actions: &mut impl IpcClient,
    events: &mut impl IpcClient,
    config: &Config,
    preset_name: &str,
    vars: &HashMap<String, String>,
    focus: bool,
    spawner: &mut impl Spawner,
    tree: &impl ProcessTree,
    exists: &dyn Fn(&str) -> bool,
) -> Result<ApplyReport, Error> {
    let preset = config.preset(preset_name).ok_or_else(|| {
        let names: Vec<&str> = config.preset_names().collect();
        Error::Launch(format!(
            "unknown preset {preset_name:?}. Configured presets: {}",
            if names.is_empty() {
                "none".to_string()
            } else {
                names.join(", ")
            }
        ))
    })?;

    let workspace_name = substitute(&preset.workspace, vars)?;
    let output = preset
        .output
        .as_deref()
        .map(|output| substitute(output, vars))
        .transpose()?;
    let windows: Vec<ResolvedWindow> = preset
        .windows
        .iter()
        .map(|window| ResolvedWindow::new(window, vars))
        .collect::<Result<_, _>>()?;

    let workspace_id = ensure_workspace(actions, &workspace_name, output.as_deref(), preset.index)?;

    events.subscribe()?;

    let needs_live_windows = windows
        .iter()
        .any(|window| window.policy == Policy::Session && window.app_id.is_some());
    let live_windows: Vec<Window> = if needs_live_windows {
        match actions.request(Request::Windows)? {
            Response::Windows(windows) => windows,
            other => {
                return Err(Error::Ipc(nirivana_ipc::Error::Niri(format!(
                    "unexpected response to Windows: {other:?}"
                ))))
            }
        }
    } else {
        Vec::new()
    };

    let timeout = Duration::from_secs(config.restore_timeout_secs);
    let mut seen = HashSet::new();
    let mut launches = Vec::new();

    for window in windows {
        let display_command = window.command.join(" ");
        let app_id = window.app_id.clone();

        if window.policy == Policy::Ignore {
            launches.push(report(
                app_id,
                display_command,
                LaunchOutcome::Skipped {
                    reason: "policy is ignore".into(),
                },
            ));
            continue;
        }

        if window.policy == Policy::Session {
            let Some(app_id_value) = app_id.as_deref() else {
                launches.push(report(
                    app_id,
                    display_command,
                    LaunchOutcome::Skipped {
                        reason: "session policy requires an app_id".into(),
                    },
                ));
                continue;
            };
            if live_windows
                .iter()
                .any(|live| live.app_id.as_deref() == Some(app_id_value))
            {
                launches.push(report(
                    app_id,
                    display_command,
                    LaunchOutcome::Skipped {
                        reason: "already running".into(),
                    },
                ));
                continue;
            }
            match spawner.spawn(&SpawnSpec {
                command: window.command,
                cwd: window.cwd,
                env: window.env,
            }) {
                Ok(_) => launches.push(report(app_id, display_command, LaunchOutcome::Launched)),
                Err(e) => launches.push(report(
                    app_id,
                    display_command,
                    LaunchOutcome::Failed {
                        reason: format!("{e}"),
                    },
                )),
            }
            continue;
        }

        if let Some(exe) = window.command.first() {
            if !exists(exe) {
                launches.push(report(
                    app_id,
                    display_command,
                    LaunchOutcome::Skipped {
                        reason: format!("launch command no longer exists: {exe}"),
                    },
                ));
                continue;
            }
        }

        let launch = Launch {
            app_id,
            command: window.command,
            cwd: window.cwd,
            env: window.env,
            placements: vec![Placement {
                workspace: by_id(workspace_id),
                size: window.size,
            }],
        };
        let outcome =
            match spawn_and_distribute(actions, events, &launch, timeout, spawner, tree, &mut seen)
            {
                Ok(outcome) => LaunchOutcome::Distributed(outcome),
                Err(e) => LaunchOutcome::Failed {
                    reason: format!("{e}"),
                },
            };
        launches.push(report(launch.app_id.clone(), display_command, outcome));
    }

    if focus {
        actions.request(Request::Action(Action::FocusWorkspace {
            reference: by_id(workspace_id),
        }))?;
    }

    Ok(ApplyReport {
        preset: preset.name.clone(),
        workspace: workspace_name,
        workspace_id,
        launches,
    })
}

/// A preset window with all substitutions applied.
struct ResolvedWindow {
    command: Vec<String>,
    app_id: Option<String>,
    policy: Policy,
    cwd: Option<PathBuf>,
    env: HashMap<String, String>,
    size: Option<(f64, f64)>,
}

impl ResolvedWindow {
    fn new(window: &PresetWindow, vars: &HashMap<String, String>) -> Result<Self, Error> {
        let command = window
            .command
            .iter()
            .map(|arg| substitute(arg, vars))
            .collect::<Result<Vec<_>, _>>()?;
        let cwd = window
            .cwd
            .as_deref()
            .map(|cwd| substitute(cwd, vars))
            .transpose()?
            .map(PathBuf::from);
        let env = window
            .env
            .iter()
            .map(|(key, value)| Ok((key.clone(), substitute(value, vars)?)))
            .collect::<Result<HashMap<_, _>, nirivana_config::SubstitutionError>>()?;
        Ok(Self {
            command,
            app_id: window.app_id.clone(),
            policy: window.policy,
            cwd,
            env,
            size: window.size,
        })
    }
}

/// Ensure the named workspace exists on the requested output and position.
fn ensure_workspace(
    actions: &mut impl IpcClient,
    name: &str,
    output: Option<&str>,
    index: Option<u8>,
) -> Result<u64, Error> {
    if index == Some(0) {
        return Err(Error::Launch(
            "preset workspace index must be 1 or greater".into(),
        ));
    }

    let live = fetch_workspaces(actions)?;
    if let Some(workspace) = live
        .iter()
        .find(|workspace| workspace.name.as_deref() == Some(name))
    {
        let id = workspace.id;
        if let Some(output) = output {
            if workspace.output.as_deref() != Some(output) {
                actions.request(Request::Action(Action::MoveWorkspaceToMonitor {
                    output: output.to_string(),
                    reference: Some(by_id(id)),
                }))?;
            }
        }
        if let Some(index) = index {
            let live = fetch_workspaces(actions)?;
            if let Some(workspace) = live.iter().find(|workspace| workspace.id == id) {
                if workspace.idx != index {
                    actions.request(Request::Action(Action::MoveWorkspaceToIndex {
                        index: index as usize,
                        reference: Some(by_id(id)),
                    }))?;
                }
            }
        }
        return Ok(id);
    }

    let target_output = output
        .map(str::to_owned)
        .or_else(|| {
            live.iter()
                .find(|workspace| workspace.is_focused)
                .and_then(|workspace| workspace.output.clone())
        })
        .or_else(|| live.first().and_then(|workspace| workspace.output.clone()))
        .ok_or_else(|| Error::Launch("no output available to create a workspace".into()))?;
    let target = trailing_empty(&live, &target_output)
        .ok_or_else(|| Error::Launch(format!("no empty workspace on output {target_output}")))?;
    actions.request(Request::Action(Action::SetWorkspaceName {
        name: name.to_string(),
        workspace: Some(by_id(target)),
    }))?;

    let live = fetch_workspaces(actions)?;
    let id = live
        .iter()
        .find(|workspace| workspace.name.as_deref() == Some(name))
        .map(|workspace| workspace.id)
        .ok_or_else(|| Error::Launch(format!("failed to create workspace {name:?}")))?;

    if let Some(index) = index {
        if let Some(workspace) = live.iter().find(|workspace| workspace.id == id) {
            if workspace.idx != index {
                actions.request(Request::Action(Action::MoveWorkspaceToIndex {
                    index: index as usize,
                    reference: Some(by_id(id)),
                }))?;
            }
        }
    }

    Ok(id)
}

/// The trailing empty workspace on `output`.
fn trailing_empty(live: &[Workspace], output: &str) -> Option<u64> {
    live.iter()
        .filter(|workspace| {
            workspace.output.as_deref() == Some(output)
                && workspace.name.is_none()
                && workspace.active_window_id.is_none()
        })
        .max_by_key(|workspace| workspace.idx)
        .map(|workspace| workspace.id)
}

fn report(app_id: Option<String>, command: String, outcome: LaunchOutcome) -> LaunchReport {
    LaunchReport {
        app_id,
        command: Some(command),
        outcome,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    use nirivana_config::{Preset, PresetWindow};
    use nirivana_ipc::niri_ipc::{Action, WorkspaceReferenceArg};
    use nirivana_testkit::fixtures::{window, window_opened_or_changed, workspace};
    use nirivana_testkit::mock::MockIpc;

    use crate::{LaunchId, ProcessTree, SpawnSpec, Spawner};

    #[derive(Default)]
    struct FakeSpawner {
        specs: Vec<SpawnSpec>,
    }

    impl Spawner for FakeSpawner {
        fn spawn(&mut self, spec: &SpawnSpec) -> Result<LaunchId, Error> {
            self.specs.push(spec.clone());
            Ok(LaunchId {
                pid: 1000 + self.specs.len() as u32,
                marker: "test".into(),
            })
        }
    }

    struct PidTree(HashSet<i32>);

    impl ProcessTree for PidTree {
        fn matches(&self, _: &LaunchId, pid: i32) -> bool {
            self.0.contains(&pid)
        }
    }

    fn config_with_preset(preset: Preset) -> Config {
        let mut config = Config::default();
        config.presets.push(preset);
        config
    }

    #[test]
    fn applies_preset_with_variables_and_focus() {
        let mut actions = MockIpc::new();
        actions.reply(Response::Workspaces(vec![workspace(
            100,
            1,
            None::<String>,
            "eDP-1",
        )]));
        actions.reply(Response::Handled);
        actions.reply(Response::Workspaces(vec![workspace(
            100,
            1,
            Some("project"),
            "eDP-1",
        )]));
        let mut events = MockIpc::new();
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(1),
        )));
        let mut spawner = FakeSpawner::default();
        let tree = PidTree(HashSet::from([10]));
        let config = config_with_preset(Preset {
            name: "project".into(),
            workspace: "project".into(),
            output: Some("eDP-1".into()),
            index: Some(2),
            windows: vec![PresetWindow {
                command: vec![
                    "ghostty".into(),
                    "--working-directory".into(),
                    "{root}".into(),
                ],
                app_id: Some("ghostty".into()),
                policy: Policy::Single,
                cwd: Some("{root}".into()),
                env: HashMap::new(),
                size: Some((0.5, 0.5)),
            }],
        });
        let vars = HashMap::from([("root".into(), "/tmp/project".into())]);

        let report = apply_preset(
            &mut actions,
            &mut events,
            &config,
            "project",
            &vars,
            true,
            &mut spawner,
            &tree,
            &|_| true,
        )
        .unwrap();

        assert_eq!(report.workspace, "project");
        assert_eq!(report.workspace_id, 100);
        assert_eq!(report.launches.len(), 1);
        assert!(matches!(
            report.launches[0].outcome,
            LaunchOutcome::Distributed(crate::DistributeOutcome::Distributed {
                placed: 1,
                total: 1
            })
        ));
        assert_eq!(
            spawner.specs[0].command,
            ["ghostty", "--working-directory", "/tmp/project"]
        );
        assert_eq!(
            spawner.specs[0].cwd.as_deref(),
            Some(Path::new("/tmp/project"))
        );

        let requests = actions.requests();
        assert!(requests.iter().any(|request| matches!(
            request,
            Request::Action(Action::SetWorkspaceName { name, .. }) if name == "project"
        )));
        assert!(requests.iter().any(|request| matches!(
            request,
            Request::Action(Action::MoveWorkspaceToIndex { index: 2, .. })
        )));
        assert!(requests.iter().any(|request| matches!(
            request,
            Request::Action(Action::MoveWindowToWorkspace {
                reference: WorkspaceReferenceArg::Id(100),
                ..
            })
        )));
        assert!(requests.iter().any(|request| matches!(
            request,
            Request::Action(Action::FocusWorkspace {
                reference: WorkspaceReferenceArg::Id(100)
            })
        )));
    }

    #[test]
    fn reuses_existing_workspace_and_skips_running_session_app() {
        let mut actions = MockIpc::new();
        actions.reply(Response::Workspaces(vec![workspace(
            100,
            1,
            Some("project"),
            "eDP-1",
        )]));
        actions.reply(Response::Windows(vec![window(
            7,
            "firefox",
            Some(10),
            Some(100),
        )]));
        let mut events = MockIpc::new();
        let mut spawner = FakeSpawner::default();
        let tree = PidTree(HashSet::new());
        let config = config_with_preset(Preset {
            name: "project".into(),
            workspace: "project".into(),
            output: None,
            index: None,
            windows: vec![PresetWindow {
                command: vec!["firefox".into()],
                app_id: Some("firefox".into()),
                policy: Policy::Session,
                cwd: None,
                env: HashMap::new(),
                size: None,
            }],
        });

        let report = apply_preset(
            &mut actions,
            &mut events,
            &config,
            "project",
            &HashMap::new(),
            false,
            &mut spawner,
            &tree,
            &|_| true,
        )
        .unwrap();

        assert_eq!(report.workspace_id, 100);
        assert_eq!(
            report.launches[0].outcome,
            LaunchOutcome::Skipped {
                reason: "already running".into()
            }
        );
        assert!(spawner.specs.is_empty());
        assert!(
            !actions
                .requests()
                .iter()
                .any(|request| matches!(request, Request::Action(Action::FocusWorkspace { .. }))),
            "focus is not requested when disabled"
        );
    }

    #[test]
    fn unknown_preset_is_an_error() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        let mut spawner = FakeSpawner::default();
        let tree = PidTree(HashSet::new());

        let err = apply_preset(
            &mut actions,
            &mut events,
            &Config::default(),
            "missing",
            &HashMap::new(),
            true,
            &mut spawner,
            &tree,
            &|_| true,
        )
        .unwrap_err();

        assert_eq!(
            err.to_string(),
            "unknown preset \"missing\". Configured presets: none"
        );
    }

    #[test]
    fn unknown_preset_error_lists_configured_names() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        let mut spawner = FakeSpawner::default();
        let tree = PidTree(HashSet::new());
        let mut config = config_with_preset(Preset {
            name: "project".into(),
            workspace: "project".into(),
            output: None,
            index: None,
            windows: vec![],
        });
        config.presets.push(Preset {
            name: "docs".into(),
            workspace: "docs".into(),
            output: None,
            index: None,
            windows: vec![],
        });

        let err = apply_preset(
            &mut actions,
            &mut events,
            &config,
            "missing",
            &HashMap::new(),
            true,
            &mut spawner,
            &tree,
            &|_| true,
        )
        .unwrap_err();

        assert_eq!(
            err.to_string(),
            "unknown preset \"missing\". Configured presets: project, docs"
        );
    }

    #[test]
    fn missing_workspace_after_rename_is_an_error() {
        let mut actions = MockIpc::new();
        actions.reply(Response::Workspaces(vec![workspace(
            100,
            1,
            None::<String>,
            "eDP-1",
        )]));
        actions.reply(Response::Handled);
        actions.reply(Response::Workspaces(vec![]));

        let err = ensure_workspace(&mut actions, "project", None, None).unwrap_err();

        assert_eq!(err.to_string(), "failed to create workspace \"project\"");
    }

    #[test]
    fn missing_variable_fails_before_touching_niri() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        let mut spawner = FakeSpawner::default();
        let tree = PidTree(HashSet::new());
        let config = config_with_preset(Preset {
            name: "project".into(),
            workspace: "project".into(),
            output: None,
            index: None,
            windows: vec![PresetWindow {
                command: vec!["ghostty".into(), "{missing}".into()],
                app_id: None,
                policy: Policy::Single,
                cwd: None,
                env: HashMap::new(),
                size: None,
            }],
        });

        let err = apply_preset(
            &mut actions,
            &mut events,
            &config,
            "project",
            &HashMap::new(),
            true,
            &mut spawner,
            &tree,
            &|_| true,
        )
        .unwrap_err();

        assert!(matches!(err, Error::Launch(message) if message.contains("missing")));
        assert!(actions.requests().is_empty());
        assert!(spawner.specs.is_empty());
    }
}
