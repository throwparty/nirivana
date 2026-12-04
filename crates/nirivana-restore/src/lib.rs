//! Restore workspaces and applications from snapshots.
//!
//! A [`Launch`] stores one application command and its recorded window
//! placements in capture order. [`spawn_and_distribute`] spawns the command once
//! and matches new windows by process identity or app_id. See FR-006 and T-009.
//! The first matching window takes the first recorded placement, the second
//! takes the second, and so on. Move each window with `focus: false` and size it
//! as a proportion of the working area.
//!
//! [`reconstruct_workspaces`] reconciles current workspaces with the recorded
//! output, position, and name before launching applications. See T-010. Recorded
//! ids are ephemeral, so match workspaces by name or relative position. Create
//! missing named workspaces and move mapped workspaces to their recorded output
//! and position.
//!
//! [`restore`] reconstructs workspaces from a [`SnapshotDocument`], then launches
//! each recorded application according to its policy and distributes its
//! windows. See T-011.

pub mod error;
pub mod preset;
pub mod spawn;

pub use error::Error;
pub use preset::{apply_preset, ApplyReport};
pub use spawn::{LaunchId, ProcTree, ProcessTree, SpawnSpec, Spawner, SystemSpawner};

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use nirivana_config::{Config, Policy};
use nirivana_ipc::niri_ipc::{
    Action, Event, Request, Response, SizeChange, Window, Workspace, WorkspaceReferenceArg,
};
use nirivana_ipc::{IpcClient, PollEvent};
use nirivana_snapshot::SnapshotDocument;

/// Store a workspace's recorded output, index, and name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedWorkspace {
    /// Store the stable workspace id from the captured [`Workspace::id`].
    pub id: u64,
    /// Store the workspace index within its output.
    pub index: u8,
    /// Store the optional workspace name.
    pub name: Option<String>,
    /// Store the workspace's output.
    pub output: String,
}

/// Store one window's target workspace and size.
#[derive(Debug, Clone)]
pub struct Placement {
    /// Identify the existing target workspace.
    pub workspace: WorkspaceReferenceArg,
    /// Store the recorded window size as a fraction of the working area.
    ///
    /// Proportions preserve the layout when an output moves or its resolution
    /// or pixel density changes. Apply them with [`SizeChange::SetProportion`].
    /// Version 1 does not support pixel-exact sizing.
    pub size: Option<(f64, f64)>,
}

/// Store one application command and its window placements in capture order.
#[derive(Debug, Clone)]
pub struct Launch {
    /// Supply an app_id fallback for singleton and wrapper applications.
    pub app_id: Option<String>,
    /// Store the command as argv.
    pub command: Vec<String>,
    /// Set the working directory for the launch.
    pub cwd: Option<PathBuf>,
    /// Add environment variables to the launch.
    pub env: HashMap<String, String>,
    /// Store one placement per window in capture order.
    pub placements: Vec<Placement>,
}

/// Report the outcome of distributing a launch's windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DistributeOutcome {
    /// Every recorded placement received a window.
    Distributed {
        /// Count the placed windows.
        placed: usize,
        /// Count the recorded placements.
        total: usize,
    },
    /// The event stream ended before every placement received a window.
    StreamEnded {
        /// Count the windows placed before the stream ended.
        placed: usize,
        /// Count the recorded placements.
        total: usize,
    },
    /// The per-launch deadline passed before every placement received a window.
    /// See FR-009 and EC-005.
    TimedOut {
        /// Count the windows placed before the deadline.
        placed: usize,
        /// Count the recorded placements.
        total: usize,
    },
}

/// Spawn `launch.command` once and distribute its windows to the recorded
/// placements. Wait at most `timeout` for all windows. See FR-009. Leave any
/// window that appears after the deadline for the outermost guard.
///
/// Match a window by the launched pid, a descendant pid, or the launch marker.
/// Fall back to app_id for singleton and wrapper applications. Share `seen`
/// across launches so a window cannot consume multiple placements. Keep
/// `actions` in request mode for move and size requests. Use `events` as a
/// second connection for the event stream. Every move sets `focus: false`, so
/// placement does not change the focused workspace.
pub fn spawn_and_distribute(
    actions: &mut impl IpcClient,
    events: &mut impl IpcClient,
    launch: &Launch,
    timeout: Duration,
    spawner: &mut impl Spawner,
    tree: &impl ProcessTree,
    seen: &mut HashSet<u64>,
) -> Result<DistributeOutcome, Error> {
    let launch_id = spawner.spawn(&SpawnSpec {
        command: launch.command.clone(),
        cwd: launch.cwd.clone(),
        env: launch.env.clone(),
    })?;

    let total = launch.placements.len();
    let mut placed = 0;
    let deadline = Instant::now() + timeout;
    while placed < total {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(DistributeOutcome::TimedOut { placed, total });
        }
        match events.poll_event(remaining)? {
            // Niri re-emits WindowOpenedOrChanged when a window's title, size,
            // or workspace changes, including after our own place actions. Only
            // the first sighting consumes a placement. Skip later sightings of
            // the same id.
            PollEvent::Event(Event::WindowOpenedOrChanged { window })
                if !seen.contains(&window.id)
                    && window_matches(launch, &launch_id, tree, &window) =>
            {
                seen.insert(window.id);
                place(actions, &window, &launch.placements[placed])?;
                placed += 1;
            }
            PollEvent::Event(_) => continue,
            PollEvent::Eof => {
                return Ok(DistributeOutcome::StreamEnded { placed, total });
            }
            PollEvent::TimedOut => continue,
        }
    }

    Ok(DistributeOutcome::Distributed { placed, total })
}

/// Return whether a new window belongs to this launch.
fn window_matches(
    launch: &Launch,
    launch_id: &LaunchId,
    tree: &impl ProcessTree,
    window: &Window,
) -> bool {
    if tree.matches(launch_id, window.pid.unwrap_or(0)) {
        return true;
    }
    launch
        .app_id
        .as_deref()
        .is_some_and(|app_id| window.app_id.as_deref() == Some(app_id))
}

/// Move a window to its placement's workspace without focusing it, then size it.
fn place(
    actions: &mut impl IpcClient,
    window: &niri_ipc::Window,
    placement: &Placement,
) -> Result<(), Error> {
    actions.request(Request::Action(Action::MoveWindowToWorkspace {
        window_id: Some(window.id),
        reference: placement.workspace.clone(),
        focus: false,
    }))?;

    if let Some((width, height)) = placement.size {
        // Niri's SetProportion takes a percentage, so 50.0 means 50%. Convert
        // the placement's fraction of the working area to that unit.
        actions.request(Request::Action(Action::SetWindowWidth {
            id: Some(window.id),
            change: SizeChange::SetProportion(width * 100.0),
        }))?;
        actions.request(Request::Action(Action::SetWindowHeight {
            id: Some(window.id),
            change: SizeChange::SetProportion(height * 100.0),
        }))?;
    }

    Ok(())
}

/// The mapping from each recorded workspace id to its live counterpart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceMapping {
    live: HashMap<u64, u64>,
    actions: usize,
}

impl WorkspaceMapping {
    /// The live workspace id for a recorded workspace id.
    pub fn live_id(&self, recorded_id: u64) -> Option<u64> {
        self.live.get(&recorded_id).copied()
    }

    /// Number of niri actions issued while reconciling.
    pub fn actions(&self) -> usize {
        self.actions
    }
}

/// Reconcile live workspaces with a recorded layout before launching any
/// application. See FR-006 and T-010.
///
/// Niri allocates workspace ids for each compositor run, so ids do not survive
/// a restart. Match named workspaces by name and unnamed workspaces by ordinal
/// position on the output. Create missing named workspaces on their recorded
/// output. Move and reorder mapped workspaces to their recorded positions.
/// Leave live workspaces without a recorded counterpart untouched. See EC-008.
///
/// Return the mapping from recorded ids to live ids and the number of issued
/// actions. Do not inspect action responses, consistent with `place`.
pub fn reconstruct_workspaces(
    actions: &mut impl IpcClient,
    recorded: &[RecordedWorkspace],
    live: &[Workspace],
) -> Result<WorkspaceMapping, Error> {
    let mut state = live.to_vec();
    let mut actions_issued = 0;
    // Named mappings determine which workspaces to create. Leave unnamed slots
    // unclaimed so a trailing empty workspace can be renamed if needed.
    let mut mapping = map_named_workspaces(recorded, &state);

    // Create named workspaces that do not exist yet, on their recorded output.
    // Each creation can add a trailing empty workspace, so re-read the state
    // before deciding the next target.
    for (output, recs) in recorded_by_output(recorded) {
        for (ordinal, r) in recs.iter().enumerate() {
            let Some(name) = &r.name else { continue };
            if mapping.contains_key(&r.id) {
                continue;
            }
            if state.iter().any(|ws| ws.name.as_deref() == Some(name)) {
                continue;
            }
            let Some(target) = naming_target(&state, output, ordinal, &mapping) else {
                continue;
            };
            actions.request(Request::Action(Action::SetWorkspaceName {
                name: name.clone(),
                workspace: Some(by_id(target)),
            }))?;
            actions_issued += 1;
            state = fetch_workspaces(actions)?;
            mapping = map_named_workspaces(recorded, &state);
        }
    }

    // Match unnamed workspaces once every named workspace exists.
    mapping = map_workspaces(recorded, &state);

    // Named workspaces are global in Niri. Put them back on their recorded
    // output before ordering them.
    let mut moved_output = false;
    for r in recorded {
        let Some(live_id) = mapping.get(&r.id).copied() else {
            continue;
        };
        let Some(ws) = state.iter().find(|ws| ws.id == live_id) else {
            continue;
        };
        if ws.output.as_deref() == Some(r.output.as_str()) {
            continue;
        }
        actions.request(Request::Action(Action::MoveWorkspaceToMonitor {
            output: r.output.clone(),
            reference: Some(by_id(live_id)),
        }))?;
        actions_issued += 1;
        moved_output = true;
    }
    if moved_output {
        state = fetch_workspaces(actions)?;
        mapping = map_workspaces(recorded, &state);
    }

    for request in plan_reorder(recorded, &state, &mapping) {
        actions.request(request)?;
        actions_issued += 1;
    }

    Ok(WorkspaceMapping {
        live: mapping,
        actions: actions_issued,
    })
}

/// Group recorded workspaces by output, ordered by their recorded position.
fn recorded_by_output(recorded: &[RecordedWorkspace]) -> BTreeMap<&str, Vec<&RecordedWorkspace>> {
    let mut by_output: BTreeMap<&str, Vec<&RecordedWorkspace>> = BTreeMap::new();
    for r in recorded {
        by_output.entry(r.output.as_str()).or_default().push(r);
    }
    for recs in by_output.values_mut() {
        recs.sort_by_key(|r| r.index);
    }
    by_output
}

/// Live workspaces on an output, ordered by their current position.
fn live_on_output<'a>(live: &'a [Workspace], output: &str) -> Vec<&'a Workspace> {
    let mut workspaces: Vec<&Workspace> = live
        .iter()
        .filter(|ws| ws.output.as_deref() == Some(output))
        .collect();
    workspaces.sort_by_key(|ws| ws.idx);
    workspaces
}

/// Match recorded named workspaces to live workspaces by name.
fn map_named_workspaces(recorded: &[RecordedWorkspace], live: &[Workspace]) -> HashMap<u64, u64> {
    let mut mapping = HashMap::new();
    let mut claimed = HashSet::new();

    for r in recorded {
        let Some(name) = &r.name else { continue };
        if let Some(ws) = live
            .iter()
            .find(|ws| ws.name.as_deref() == Some(name) && !claimed.contains(&ws.id))
        {
            mapping.insert(r.id, ws.id);
            claimed.insert(ws.id);
        }
    }

    mapping
}

/// Match recorded workspaces to live workspaces by name, then by ordinal
/// position for unnamed workspaces.
fn map_workspaces(recorded: &[RecordedWorkspace], live: &[Workspace]) -> HashMap<u64, u64> {
    let mut mapping = map_named_workspaces(recorded, live);
    let mut claimed: HashSet<u64> = mapping.values().copied().collect();

    for (output, recs) in recorded_by_output(recorded) {
        let live_on = live_on_output(live, output);
        for (ordinal, r) in recs.iter().enumerate() {
            if r.name.is_some() || mapping.contains_key(&r.id) {
                continue;
            }
            // Prefer the workspace already at the recorded position, then the
            // next unnamed workspace, since named workspaces may occupy slots.
            let candidate = live_on
                .get(ordinal)
                .filter(|ws| ws.name.is_none() && !claimed.contains(&ws.id))
                .copied()
                .or_else(|| {
                    live_on
                        .iter()
                        .skip(ordinal)
                        .find(|ws| ws.name.is_none() && !claimed.contains(&ws.id))
                        .copied()
                });
            let Some(ws) = candidate else {
                continue;
            };
            mapping.insert(r.id, ws.id);
            claimed.insert(ws.id);
        }
    }

    mapping
}

/// Choose an empty workspace to rename for a missing named workspace. Prefer
/// the workspace at the recorded position, then try the trailing empty one.
fn naming_target(
    live: &[Workspace],
    output: &str,
    ordinal: usize,
    mapping: &HashMap<u64, u64>,
) -> Option<u64> {
    let claimed: HashSet<u64> = mapping.values().copied().collect();
    let live_on = live_on_output(live, output);

    if let Some(ws) = live_on.get(ordinal) {
        if ws.name.is_none() && ws.active_window_id.is_none() && !claimed.contains(&ws.id) {
            return Some(ws.id);
        }
    }

    live_on
        .iter()
        .rev()
        .find(|ws| ws.name.is_none() && ws.active_window_id.is_none() && !claimed.contains(&ws.id))
        .map(|ws| ws.id)
}

/// Read the current workspace list through a request-mode connection.
pub(crate) fn fetch_workspaces(actions: &mut impl IpcClient) -> Result<Vec<Workspace>, Error> {
    match actions.request(Request::Workspaces)? {
        Response::Workspaces(workspaces) => Ok(workspaces),
        other => Err(Error::Ipc(nirivana_ipc::Error::Niri(format!(
            "unexpected response to Workspaces: {other:?}"
        )))),
    }
}

/// Compute the moves that put every mapped workspace at its recorded ordinal
/// position on its output.
///
/// Process targets in recorded order and move each to its final position.
/// Earlier positions remain settled. Unmapped live workspaces shift with these
/// moves but otherwise remain unchanged.
fn plan_reorder(
    recorded: &[RecordedWorkspace],
    live: &[Workspace],
    mapping: &HashMap<u64, u64>,
) -> Vec<Request> {
    let mut requests = Vec::new();

    for (output, recs) in recorded_by_output(recorded) {
        let live_on = live_on_output(live, output);
        let mut current: Vec<u64> = live_on.iter().map(|ws| ws.id).collect();
        for (ordinal, r) in recs.iter().enumerate() {
            let Some(live_id) = mapping.get(&r.id).copied() else {
                continue;
            };
            let Some(position) = current.iter().position(|id| *id == live_id) else {
                continue;
            };
            if position == ordinal || ordinal >= current.len() {
                continue;
            }
            current.remove(position);
            current.insert(ordinal, live_id);
            requests.push(Request::Action(Action::MoveWorkspaceToIndex {
                index: ordinal + 1,
                reference: Some(by_id(live_id)),
            }));
        }
    }

    requests
}

/// The reference used to target a workspace by its stable id.
pub(crate) fn by_id(id: u64) -> WorkspaceReferenceArg {
    WorkspaceReferenceArg::Id(id)
}

/// Report the outcome of restoring one recorded application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchOutcome {
    /// Window placement completed, timed out, or stopped when the event stream
    /// ended. [`DistributeOutcome`] stores the outcome and counts.
    Distributed(DistributeOutcome),
    /// The `session` policy launched the application once so it could restore
    /// itself.
    Launched,
    /// Restore did not launch the application because its policy or a missing
    /// requirement prevented the launch.
    Skipped {
        /// Explain why restore skipped the application.
        reason: String,
    },
    /// The application failed to launch or place windows. Restore continued
    /// without it.
    Failed {
        /// Explain why the application failed.
        reason: String,
    },
}

/// The outcome of restoring one recorded application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchReport {
    /// The recorded app_id, if any.
    pub app_id: Option<String>,
    /// The recorded launch command, if any.
    pub command: Option<String>,
    /// What happened for this application.
    pub outcome: LaunchOutcome,
}

/// The overall outcome of a full restore run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    /// Number of workspace reconstruction actions issued.
    pub reconstructed_workspaces: usize,
    /// Recorded workspaces skipped because their output was not connected.
    pub skipped_workspaces: Vec<String>,
    /// Recorded workspaces that could not be matched or created.
    pub unmapped_workspaces: Vec<String>,
    /// Per-application outcomes, in snapshot order.
    pub launches: Vec<LaunchReport>,
}

/// Restore a snapshot document. See T-011.
///
/// Reconstruct workspaces first. See T-010. For each recorded application,
/// resolve its launch command and policy from `[applications]`. Configuration
/// overrides the recorded command. See FR-005 and AC-005. Skip the application
/// if its resolved executable no longer exists. See EC-007. Otherwise, launch
/// it according to its policy and distribute its windows to their recorded
/// workspaces.
///
/// The `single` policy launches once and places every recorded window. The
/// `per-window` policy launches once per recorded window. The `session` policy
/// launches only when the app is not running and lets it restore itself. The
/// `ignore` policy does nothing.
///
/// The `exists` predicate checks whether the resolved executable is present.
/// The binary uses [`nirivana_launch::executable_exists`], while tests inject a
/// deterministic predicate. Tests replace `spawner` and `tree` to control
/// process launching and window correlation.
pub fn restore<E: Fn(&str) -> bool>(
    actions: &mut impl IpcClient,
    events: &mut impl IpcClient,
    doc: &SnapshotDocument,
    config: &Config,
    exists: E,
    spawner: &mut impl Spawner,
    tree: &impl ProcessTree,
) -> Result<RestoreReport, Error> {
    let connected: HashSet<String> = match actions.request(Request::Outputs)? {
        Response::Outputs(outputs) => outputs.keys().cloned().collect(),
        other => {
            return Err(Error::Ipc(nirivana_ipc::Error::Niri(format!(
                "unexpected response to Outputs: {other:?}"
            ))))
        }
    };

    let mut recorded: Vec<RecordedWorkspace> = Vec::new();
    let mut skipped_workspaces: Vec<String> = Vec::new();
    for (output, by_index) in &doc.workspaces {
        for (&index, record) in by_index {
            if !connected.contains(output.as_str()) {
                skipped_workspaces.push(format!("{}/{}", output, record.id));
                continue;
            }
            // The trailing empty workspace is a niri implementation detail,
            // not a restoration target.
            if record.window_ids.is_empty() && record.name.is_none() {
                continue;
            }
            recorded.push(RecordedWorkspace {
                id: record.id,
                index,
                name: record.name.clone(),
                output: output.clone(),
            });
        }
    }
    skipped_workspaces.sort_unstable();

    let live = match actions.request(Request::Workspaces)? {
        Response::Workspaces(workspaces) => workspaces,
        other => {
            return Err(Error::Ipc(nirivana_ipc::Error::Niri(format!(
                "unexpected response to Workspaces: {other:?}"
            ))))
        }
    };
    let workspace_mapping = reconstruct_workspaces(actions, &recorded, &live)?;
    let mut unmapped_workspaces: Vec<String> = recorded
        .iter()
        .filter(|workspace| workspace_mapping.live_id(workspace.id).is_none())
        .map(|workspace| {
            format!(
                "{}/{}",
                workspace.output,
                workspace
                    .name
                    .clone()
                    .unwrap_or_else(|| workspace.id.to_string())
            )
        })
        .collect();
    unmapped_workspaces.sort_unstable();

    let session_app_ids: HashSet<&str> = doc
        .applications
        .iter()
        .filter_map(|app| app.app_id.as_deref())
        .filter(|app_id| {
            config
                .application(app_id)
                .is_some_and(|app| app.policy == Policy::Session)
        })
        .collect();
    let live_windows: Vec<Window> = if session_app_ids.is_empty() {
        Vec::new()
    } else {
        match actions.request(Request::Windows)? {
            Response::Windows(windows) => windows,
            other => {
                return Err(Error::Ipc(nirivana_ipc::Error::Niri(format!(
                    "unexpected response to Windows: {other:?}"
                ))))
            }
        }
    };

    events.subscribe()?;

    let timeout = Duration::from_secs(config.restore_timeout_secs);
    let mut seen = HashSet::new();
    let mut launches = Vec::new();

    for app in &doc.applications {
        let app_config = app.app_id.as_deref().and_then(|id| config.application(id));
        let policy = app_config.map(|app| app.policy).unwrap_or(Policy::Single);
        let command = app_config
            .and_then(|app| app.command.clone())
            .or_else(|| app.launch_command.as_ref().map(|exe| vec![exe.clone()]));
        let display_command = command.as_ref().map(|command| command.join(" "));
        let cwd = app_config
            .and_then(|app| app.cwd.as_ref())
            .map(PathBuf::from);
        let env = app_config.map(|app| app.env.clone()).unwrap_or_default();
        let app_id = app.app_id.clone();

        let Some(command) = command else {
            launches.push(launch_report(
                app_id,
                display_command,
                LaunchOutcome::Skipped {
                    reason: "no launch command recorded".into(),
                },
            ));
            continue;
        };
        if command.is_empty() {
            launches.push(launch_report(
                app_id,
                display_command,
                LaunchOutcome::Skipped {
                    reason: "empty launch command".into(),
                },
            ));
            continue;
        }
        if let Some(exe) = command.first() {
            if !exists(exe) {
                launches.push(launch_report(
                    app_id,
                    display_command,
                    LaunchOutcome::Skipped {
                        reason: format!("launch command no longer exists: {exe}"),
                    },
                ));
                continue;
            }
        }

        if policy == Policy::Ignore {
            launches.push(launch_report(
                app_id,
                display_command,
                LaunchOutcome::Skipped {
                    reason: "policy is ignore".into(),
                },
            ));
            continue;
        }

        if policy == Policy::Session {
            let Some(app_id_value) = app_id.as_deref() else {
                launches.push(launch_report(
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
                .any(|window| window.app_id.as_deref() == Some(app_id_value))
            {
                launches.push(launch_report(
                    app_id,
                    display_command,
                    LaunchOutcome::Skipped {
                        reason: "already running".into(),
                    },
                ));
                continue;
            }
            match spawner.spawn(&SpawnSpec { command, cwd, env }) {
                Ok(_) => launches.push(launch_report(
                    app_id,
                    display_command,
                    LaunchOutcome::Launched,
                )),
                Err(e) => launches.push(launch_report(
                    app_id,
                    display_command,
                    LaunchOutcome::Failed {
                        reason: format!("{e}"),
                    },
                )),
            }
            continue;
        }

        let placements: Vec<Placement> = app
            .window_ids
            .iter()
            .filter_map(|window_id| placement_for(doc, *window_id, &connected, &workspace_mapping))
            .collect();

        if policy == Policy::PerWindow {
            if placements.is_empty() {
                launches.push(launch_report(
                    app_id,
                    display_command,
                    LaunchOutcome::Skipped {
                        reason: "no recorded windows".into(),
                    },
                ));
                continue;
            }

            let total = placements.len();
            let mut placed = 0;
            let mut timed_out = false;
            let mut stream_ended = false;
            let mut failure = None;

            for placement in placements {
                let launch = Launch {
                    app_id: app_id.clone(),
                    command: command.clone(),
                    cwd: cwd.clone(),
                    env: env.clone(),
                    placements: vec![placement],
                };
                match spawn_and_distribute(
                    actions, events, &launch, timeout, spawner, tree, &mut seen,
                ) {
                    Ok(DistributeOutcome::Distributed {
                        placed: this_placed,
                        ..
                    }) => placed += this_placed,
                    Ok(DistributeOutcome::TimedOut {
                        placed: this_placed,
                        ..
                    }) => {
                        placed += this_placed;
                        timed_out = true;
                    }
                    Ok(DistributeOutcome::StreamEnded {
                        placed: this_placed,
                        ..
                    }) => {
                        placed += this_placed;
                        stream_ended = true;
                    }
                    Err(e) => {
                        failure = Some(format!("{e}"));
                        break;
                    }
                }
            }

            let outcome = match failure {
                Some(reason) => LaunchOutcome::Failed { reason },
                None if timed_out => {
                    LaunchOutcome::Distributed(DistributeOutcome::TimedOut { placed, total })
                }
                None if stream_ended => {
                    LaunchOutcome::Distributed(DistributeOutcome::StreamEnded { placed, total })
                }
                None => {
                    LaunchOutcome::Distributed(DistributeOutcome::Distributed { placed, total })
                }
            };
            launches.push(launch_report(app_id, display_command, outcome));
            continue;
        }

        let launch = Launch {
            app_id: app_id.clone(),
            command,
            cwd,
            env,
            placements,
        };
        let outcome =
            match spawn_and_distribute(actions, events, &launch, timeout, spawner, tree, &mut seen)
            {
                Ok(outcome) => LaunchOutcome::Distributed(outcome),
                Err(e) => LaunchOutcome::Failed {
                    reason: format!("{e}"),
                },
            };
        launches.push(launch_report(app_id, display_command, outcome));
    }

    Ok(RestoreReport {
        reconstructed_workspaces: workspace_mapping.actions(),
        skipped_workspaces,
        unmapped_workspaces,
        launches,
    })
}

/// Build one application's report entry.
fn launch_report(
    app_id: Option<String>,
    command: Option<String>,
    outcome: LaunchOutcome,
) -> LaunchReport {
    LaunchReport {
        app_id,
        command,
        outcome,
    }
}

/// Build a recorded window's placement from its reconciled live workspace id
/// and its size relative to the output's working area.
///
/// Return no placement when the recorded workspace's output is disconnected.
/// Leave those windows where they appear instead of guessing an output. See
/// EC-004. Also leave windows alone when their recorded workspace has no live
/// match.
fn placement_for(
    doc: &SnapshotDocument,
    window_id: u64,
    connected: &HashSet<String>,
    mapping: &WorkspaceMapping,
) -> Option<Placement> {
    let window = doc.windows.get(&window_id)?;
    let workspace_id = window.workspace_id?;
    let output = doc.workspaces.iter().find_map(|(out, by_index)| {
        by_index
            .values()
            .find(|record| record.id == workspace_id)
            .map(|_| out.as_str())
    })?;
    if !connected.contains(output) {
        return None;
    }
    Some(Placement {
        workspace: by_id(mapping.live_id(workspace_id)?),
        size: window_proportion(doc, output, window),
    })
}

/// The recorded window size as a fraction of the working area of its output.
fn window_proportion(doc: &SnapshotDocument, output: &str, window: &Window) -> Option<(f64, f64)> {
    let logical = doc.outputs.get(output)?.logical.as_ref()?;
    let (w, h) = window.layout.window_size;
    if w <= 0 || h <= 0 || logical.width == 0 || logical.height == 0 {
        return None;
    }
    Some((
        w as f64 / logical.width as f64,
        h as f64 / logical.height as f64,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nirivana_config::{ApplicationConfig, Config};
    use nirivana_ipc::niri_ipc::Request;
    use nirivana_snapshot::{ApplicationRecord, WorkspaceRecord};
    use nirivana_testkit::fixtures::{
        output, window, window_closed, window_opened_or_changed, workspace,
    };
    use nirivana_testkit::mock::MockIpc;

    fn launch(placements: Vec<Placement>) -> Launch {
        Launch {
            app_id: Some("ghostty".into()),
            command: vec!["ghostty".into()],
            cwd: None,
            env: HashMap::new(),
            placements,
        }
    }

    #[derive(Default)]
    struct FakeSpawner {
        specs: Vec<SpawnSpec>,
        failures: usize,
    }

    impl Spawner for FakeSpawner {
        fn spawn(&mut self, spec: &SpawnSpec) -> Result<LaunchId, Error> {
            self.specs.push(spec.clone());
            if self.failures > 0 {
                self.failures -= 1;
                return Err(Error::Launch("spawn rejected".into()));
            }
            Ok(LaunchId {
                pid: 1000 + self.specs.len() as u32,
                marker: "test".into(),
            })
        }
    }

    /// A process tree that never matches, leaving app_id fallback in charge.
    struct NoTree;

    impl ProcessTree for NoTree {
        fn matches(&self, _: &LaunchId, _: i32) -> bool {
            false
        }
    }

    /// A process tree that matches the listed pids.
    struct PidTree(HashSet<i32>);

    impl ProcessTree for PidTree {
        fn matches(&self, _: &LaunchId, pid: i32) -> bool {
            self.0.contains(&pid)
        }
    }

    fn run_distribute(
        actions: &mut impl IpcClient,
        events: &mut impl IpcClient,
        launch: &Launch,
        timeout: Duration,
    ) -> Result<DistributeOutcome, Error> {
        let mut spawner = FakeSpawner::default();
        let tree = NoTree;
        let mut seen = HashSet::new();
        spawn_and_distribute(
            actions,
            events,
            launch,
            timeout,
            &mut spawner,
            &tree,
            &mut seen,
        )
    }

    fn run_restore<E: Fn(&str) -> bool>(
        actions: &mut impl IpcClient,
        events: &mut impl IpcClient,
        doc: &SnapshotDocument,
        config: &Config,
        exists: E,
    ) -> Result<RestoreReport, Error> {
        let mut spawner = FakeSpawner::default();
        let tree = NoTree;
        restore(actions, events, doc, config, exists, &mut spawner, &tree)
    }

    fn placements(indices: &[u8]) -> Vec<Placement> {
        indices
            .iter()
            .map(|&i| Placement {
                workspace: WorkspaceReferenceArg::Index(i),
                size: Some((0.5, 0.5)),
            })
            .collect()
    }

    fn always_exists(_exe: &str) -> bool {
        true
    }

    fn test_timeout() -> Duration {
        Duration::from_secs(1)
    }

    fn reply_outputs(actions: &mut MockIpc, names: &[&str]) {
        use std::collections::HashMap as Map;
        actions.reply(Response::Outputs(
            names
                .iter()
                .map(|n| (n.to_string(), output(n)))
                .collect::<Map<_, _>>(),
        ));
    }

    fn all_connected() -> HashSet<String> {
        HashSet::from(["eDP-1".to_string()])
    }

    #[test]
    fn distributes_windows_fifo_to_recorded_placements() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        events.subscribe().unwrap();
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(1),
        )));
        events.event(window_opened_or_changed(window(
            41,
            "ghostty",
            Some(10),
            Some(1),
        )));

        let outcome = run_distribute(
            &mut actions,
            &mut events,
            &launch(placements(&[3, 5])),
            test_timeout(),
        )
        .unwrap();

        assert_eq!(
            outcome,
            DistributeOutcome::Distributed {
                placed: 2,
                total: 2
            }
        );
        let requests = actions.requests();
        assert!(matches!(
            &requests[0],
            Request::Action(Action::MoveWindowToWorkspace {
                window_id: Some(40),
                reference: WorkspaceReferenceArg::Index(3),
                focus: false,
            })
        ));
        assert!(matches!(
            &requests[3],
            Request::Action(Action::MoveWindowToWorkspace {
                window_id: Some(41),
                reference: WorkspaceReferenceArg::Index(5),
                focus: false,
            })
        ));
    }

    #[test]
    fn ignores_unrelated_windows_and_closed_events_between_matches() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        events.subscribe().unwrap();
        events.event(window_opened_or_changed(window(
            1,
            "firefox",
            Some(20),
            Some(1),
        )));
        events.event(window_closed(1));
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(1),
        )));
        events.event(window_opened_or_changed(window(
            41,
            "ghostty",
            Some(10),
            Some(1),
        )));

        let outcome = run_distribute(
            &mut actions,
            &mut events,
            &launch(placements(&[3, 5])),
            test_timeout(),
        )
        .unwrap();

        assert_eq!(
            outcome,
            DistributeOutcome::Distributed {
                placed: 2,
                total: 2
            }
        );
        let requests = actions.requests();
        assert!(matches!(
            &requests[0],
            Request::Action(Action::MoveWindowToWorkspace {
                window_id: Some(40),
                reference: WorkspaceReferenceArg::Index(3),
                ..
            })
        ));
        assert!(matches!(
            &requests[3],
            Request::Action(Action::MoveWindowToWorkspace {
                window_id: Some(41),
                reference: WorkspaceReferenceArg::Index(5),
                ..
            })
        ));
    }

    #[test]
    fn refires_of_the_same_window_do_not_consume_placements() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        events.subscribe().unwrap();
        // Niri re-emits WindowOpenedOrChanged after our move and size actions.
        // These events can interleave with new windows. Each distinct window
        // must take exactly one placement in first-sighting order.
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(1),
        )));
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(2),
        )));
        events.event(window_opened_or_changed(window(
            41,
            "ghostty",
            Some(10),
            Some(2),
        )));
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(3),
        )));

        let outcome = run_distribute(
            &mut actions,
            &mut events,
            &launch(placements(&[3, 5])),
            test_timeout(),
        )
        .unwrap();

        assert_eq!(
            outcome,
            DistributeOutcome::Distributed {
                placed: 2,
                total: 2
            }
        );
        // The first sighting of window 40 took placement[0], and window 41 took
        // placement[1]. Repeated events for window 40 took no placement.
        let requests = actions.requests();
        assert!(matches!(
            &requests[0],
            Request::Action(Action::MoveWindowToWorkspace {
                window_id: Some(40),
                reference: WorkspaceReferenceArg::Index(3),
                ..
            })
        ));
        assert!(matches!(
            &requests[3],
            Request::Action(Action::MoveWindowToWorkspace {
                window_id: Some(41),
                reference: WorkspaceReferenceArg::Index(5),
                ..
            })
        ));
    }

    #[test]
    fn reports_stream_end_before_all_placements_filled() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        events.subscribe().unwrap();
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(1),
        )));

        let outcome = run_distribute(
            &mut actions,
            &mut events,
            &launch(placements(&[3, 5])),
            test_timeout(),
        )
        .unwrap();

        assert_eq!(
            outcome,
            DistributeOutcome::StreamEnded {
                placed: 1,
                total: 2
            }
        );
    }

    #[test]
    fn applies_size_to_each_placed_window() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        events.subscribe().unwrap();
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(1),
        )));

        let outcome = run_distribute(
            &mut actions,
            &mut events,
            &launch(placements(&[3])),
            test_timeout(),
        )
        .unwrap();

        assert_eq!(
            outcome,
            DistributeOutcome::Distributed {
                placed: 1,
                total: 1
            }
        );
        let requests = actions.requests();
        assert!(matches!(
            &requests[1],
            Request::Action(Action::SetWindowWidth {
                id: Some(40),
                change: SizeChange::SetProportion(50.0),
            })
        ));
        assert!(matches!(
            &requests[2],
            Request::Action(Action::SetWindowHeight {
                id: Some(40),
                change: SizeChange::SetProportion(50.0),
            })
        ));
    }

    #[test]
    fn empty_placements_distributes_immediately() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        events.subscribe().unwrap();

        let outcome =
            run_distribute(&mut actions, &mut events, &launch(vec![]), test_timeout()).unwrap();

        assert_eq!(
            outcome,
            DistributeOutcome::Distributed {
                placed: 0,
                total: 0
            }
        );
        assert!(actions.requests().is_empty(), "no placement requests");
    }

    fn recorded(id: u64, index: u8, name: Option<&str>, output: &str) -> RecordedWorkspace {
        RecordedWorkspace {
            id,
            index,
            name: name.map(String::from),
            output: output.into(),
        }
    }

    #[test]
    fn no_actions_when_layout_already_matches() {
        let mut actions = MockIpc::new();
        let recorded = vec![recorded(1, 0, Some("meta"), "eDP-1")];
        // The new compositor assigns an unrelated live id to the same workspace.
        let live = vec![workspace(999, 0, Some("meta"), "eDP-1")];

        let mapping = reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        assert_eq!(mapping.actions(), 0);
        assert_eq!(mapping.live_id(1), Some(999));
        assert!(actions.requests().is_empty(), "layout already matches");
    }

    #[test]
    fn creates_a_missing_named_workspace_instead_of_renaming() {
        let mut actions = MockIpc::new();
        let recorded = vec![recorded(1, 0, Some("meta"), "eDP-1")];
        let live = vec![
            workspace(1, 0, Some("old"), "eDP-1"),
            workspace(2, 1, None::<String>, "eDP-1"),
        ];
        // After naming the trailing empty workspace, niri appends another
        // empty at the bottom.
        actions.reply(Response::Handled);
        actions.reply(Response::Workspaces(vec![
            workspace(1, 0, Some("old"), "eDP-1"),
            workspace(2, 1, Some("meta"), "eDP-1"),
            workspace(3, 2, None::<String>, "eDP-1"),
        ]));

        let mapping = reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        assert_eq!(mapping.live_id(1), Some(2), "mapped to the new named one");
        assert!(
            actions.requests().iter().any(|request| matches!(
                request,
                Request::Action(Action::SetWorkspaceName {
                    name,
                    workspace: Some(WorkspaceReferenceArg::Id(2)),
                }) if name == "meta"
            )),
            "the trailing empty is named"
        );
        assert!(
            !actions.requests().iter().any(|request| matches!(
                request,
                Request::Action(Action::SetWorkspaceName {
                    workspace: Some(WorkspaceReferenceArg::Id(1)),
                    ..
                })
            )),
            "the pre-existing workspace keeps its name"
        );
    }

    #[test]
    fn creates_missing_named_workspaces_in_recorded_order() {
        let mut actions = MockIpc::new();
        let recorded = vec![
            recorded(1, 0, Some("meta"), "eDP-1"),
            recorded(2, 1, Some("agentkit"), "eDP-1"),
        ];
        let live = vec![workspace(10, 1, None::<String>, "eDP-1")];
        actions.reply(Response::Handled);
        actions.reply(Response::Workspaces(vec![
            workspace(10, 1, Some("meta"), "eDP-1"),
            workspace(11, 2, None::<String>, "eDP-1"),
        ]));
        actions.reply(Response::Handled);
        actions.reply(Response::Workspaces(vec![
            workspace(10, 1, Some("meta"), "eDP-1"),
            workspace(11, 2, Some("agentkit"), "eDP-1"),
            workspace(12, 3, None::<String>, "eDP-1"),
        ]));

        let mapping = reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        assert_eq!(mapping.live_id(1), Some(10));
        assert_eq!(mapping.live_id(2), Some(11));
        assert_eq!(mapping.actions(), 2);
        assert!(matches!(
            &actions.requests()[0],
            Request::Action(Action::SetWorkspaceName {
                name,
                workspace: Some(WorkspaceReferenceArg::Id(10)),
            }) if name == "meta"
        ));
        assert!(matches!(
            &actions.requests()[2],
            Request::Action(Action::SetWorkspaceName {
                name,
                workspace: Some(WorkspaceReferenceArg::Id(11)),
            }) if name == "agentkit"
        ));
    }

    #[test]
    fn reorders_mapped_workspaces_to_recorded_positions() {
        let mut actions = MockIpc::new();
        // Recorded order is "second", "first". Live order is the reverse.
        let recorded = vec![
            recorded(1, 0, Some("second"), "eDP-1"),
            recorded(2, 1, Some("first"), "eDP-1"),
        ];
        let live = vec![
            workspace(10, 1, Some("first"), "eDP-1"),
            workspace(11, 2, Some("second"), "eDP-1"),
        ];

        let mapping = reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        assert_eq!(mapping.live_id(1), Some(11));
        assert_eq!(mapping.live_id(2), Some(10));
        assert_eq!(mapping.actions(), 1, "one move puts both in order");
        assert!(matches!(
            &actions.requests()[0],
            Request::Action(Action::MoveWorkspaceToIndex {
                index: 1,
                reference: Some(WorkspaceReferenceArg::Id(11)),
            })
        ));
    }

    #[test]
    fn moves_a_named_workspace_to_its_recorded_output() {
        let mut actions = MockIpc::new();
        let recorded = vec![recorded(1, 0, Some("meta"), "HDMI-A-1")];
        let live = vec![workspace(10, 1, Some("meta"), "eDP-1")];
        actions.reply(Response::Handled);
        actions.reply(Response::Workspaces(vec![workspace(
            10,
            1,
            Some("meta"),
            "HDMI-A-1",
        )]));

        let mapping = reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        assert_eq!(mapping.live_id(1), Some(10));
        assert!(matches!(
            &actions.requests()[0],
            Request::Action(Action::MoveWorkspaceToMonitor {
                output,
                reference: Some(WorkspaceReferenceArg::Id(10)),
            }) if output == "HDMI-A-1"
        ));
    }

    #[test]
    fn moves_named_workspaces_between_outputs() {
        let mut actions = MockIpc::new();
        let recorded = vec![
            recorded(1, 0, Some("meta"), "HDMI-A-1"),
            recorded(2, 0, Some("web"), "eDP-1"),
        ];
        let live = vec![
            workspace(10, 1, Some("meta"), "eDP-1"),
            workspace(11, 1, Some("web"), "HDMI-A-1"),
        ];
        actions.reply(Response::Handled);
        actions.reply(Response::Handled);
        actions.reply(Response::Workspaces(vec![
            workspace(10, 1, Some("meta"), "HDMI-A-1"),
            workspace(11, 1, Some("web"), "eDP-1"),
        ]));

        let mapping = reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        assert_eq!(mapping.live_id(1), Some(10));
        assert_eq!(mapping.live_id(2), Some(11));
        let moves: Vec<_> = actions
            .requests()
            .iter()
            .filter_map(|request| match request {
                Request::Action(Action::MoveWorkspaceToMonitor { output, reference }) => {
                    Some((output.as_str(), reference.clone()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            moves,
            vec![
                ("HDMI-A-1", Some(WorkspaceReferenceArg::Id(10))),
                ("eDP-1", Some(WorkspaceReferenceArg::Id(11))),
            ]
        );
    }

    #[test]
    fn unmatched_workspaces_are_left_untouched() {
        let mut actions = MockIpc::new();
        let recorded = vec![recorded(1, 0, Some("meta"), "eDP-1")];
        // id 11 is live but not recorded.
        let live = vec![
            workspace(10, 1, Some("meta"), "eDP-1"),
            workspace(11, 2, Some("other"), "eDP-1"),
        ];

        let mapping = reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        assert_eq!(mapping.actions(), 0);
        assert!(actions.requests().is_empty());
    }

    #[test]
    fn all_references_target_workspaces_by_id_never_focused() {
        let mut actions = MockIpc::new();
        let recorded = vec![recorded(1, 0, Some("meta"), "HDMI-A-1")];
        let live = vec![workspace(10, 1, Some("meta"), "eDP-1")];
        actions.reply(Response::Handled);
        actions.reply(Response::Workspaces(vec![workspace(
            10,
            1,
            Some("meta"),
            "HDMI-A-1",
        )]));

        reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        for request in actions.requests() {
            let reference = match request {
                Request::Action(Action::SetWorkspaceName { workspace, .. }) => workspace,
                Request::Action(Action::MoveWorkspaceToIndex { reference, .. }) => reference,
                Request::Action(Action::MoveWorkspaceToMonitor { reference, .. }) => reference,
                _ => continue,
            };
            assert!(
                matches!(reference, Some(WorkspaceReferenceArg::Id(_))),
                "workspace targeted by id so the focused workspace is never implicit: {request:?}"
            );
        }
    }

    fn doc_with(
        workspaces: Vec<(String, u8, WorkspaceRecord)>,
        applications: Vec<ApplicationRecord>,
    ) -> SnapshotDocument {
        use std::collections::HashMap as Map;
        let mut by_output: Map<String, Map<u8, WorkspaceRecord>> = Map::new();
        for (output, index, record) in workspaces {
            by_output.entry(output).or_default().insert(index, record);
        }
        SnapshotDocument {
            version: 1,
            outputs: Map::from([("eDP-1".into(), output("eDP-1"))]),
            workspaces: by_output,
            applications,
            windows: Map::new(),
        }
    }

    fn mark_ghostty(doc: &mut SnapshotDocument, window_id: u64, workspace_id: u64) {
        doc.windows.insert(
            window_id,
            window(
                window_id,
                "ghostty",
                Some(100 + window_id as i32),
                Some(workspace_id),
            ),
        );
    }

    #[test]
    fn restore_reconstructs_workspaces_before_spawn_and_places_windows() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![
            workspace(1, 1, Some("other"), "eDP-1"),
            workspace(2, 0, Some("web"), "eDP-1"),
            workspace(3, 2, None::<String>, "eDP-1"),
        ]));
        // Naming the trailing empty workspace creates another empty below it.
        actions.reply(Response::Handled);
        actions.reply(Response::Workspaces(vec![
            workspace(1, 1, Some("other"), "eDP-1"),
            workspace(2, 0, Some("web"), "eDP-1"),
            workspace(3, 2, Some("meta"), "eDP-1"),
            workspace(4, 3, None::<String>, "eDP-1"),
        ]));
        let mut events = MockIpc::new();
        events.event(window_opened_or_changed(window(
            11,
            "ghostty",
            Some(5),
            Some(1),
        )));
        events.event(window_opened_or_changed(window(
            12,
            "ghostty",
            Some(5),
            Some(1),
        )));

        let mut doc = doc_with(
            vec![
                (
                    "eDP-1".into(),
                    0,
                    WorkspaceRecord {
                        id: 1,
                        name: Some("meta".into()),
                        window_ids: vec![11, 12],
                    },
                ),
                (
                    "eDP-1".into(),
                    1,
                    WorkspaceRecord {
                        id: 2,
                        name: Some("web".into()),
                        window_ids: vec![],
                    },
                ),
            ],
            vec![ApplicationRecord {
                app_id: Some("ghostty".into()),
                launch_command: Some("/usr/bin/ghostty".into()),
                window_ids: vec![11, 12],
            }],
        );
        mark_ghostty(&mut doc, 11, 1);
        mark_ghostty(&mut doc, 12, 1);

        let mut spawner = FakeSpawner::default();
        let tree = NoTree;
        let report = restore(
            &mut actions,
            &mut events,
            &doc,
            &Config::default(),
            always_exists,
            &mut spawner,
            &tree,
        )
        .unwrap();

        assert!(
            report.reconstructed_workspaces > 0,
            "recorded layout differs from live, so reconstruction should act"
        );
        assert_eq!(report.launches.len(), 1);
        assert!(matches!(
            &report.launches[0].outcome,
            LaunchOutcome::Distributed(DistributeOutcome::Distributed {
                placed: 2,
                total: 2
            })
        ));
        assert_eq!(spawner.specs.len(), 1);
        assert_eq!(spawner.specs[0].command, ["/usr/bin/ghostty"]);

        // Only reconstruction and placement actions reach niri.
        let requests = actions.requests();
        for request in requests {
            match request {
                Request::Outputs
                | Request::Workspaces
                | Request::Action(Action::MoveWorkspaceToMonitor { .. })
                | Request::Action(Action::MoveWorkspaceToIndex { .. })
                | Request::Action(Action::SetWorkspaceName { .. })
                | Request::Action(Action::MoveWindowToWorkspace { .. })
                | Request::Action(Action::SetWindowWidth { .. })
                | Request::Action(Action::SetWindowHeight { .. }) => {}
                _ => panic!("unexpected request: {request:?}"),
            }
        }

        // Both windows go to the created workspace for recorded id 1, sized
        // proportionally.
        let placed: Vec<_> = requests
            .iter()
            .filter_map(|r| match r {
                Request::Action(Action::MoveWindowToWorkspace { reference, .. }) => Some(reference),
                _ => None,
            })
            .collect();
        assert_eq!(placed, vec![&WorkspaceReferenceArg::Id(3); 2]);
    }

    #[test]
    fn restore_skips_application_without_command_and_launches_without_app_id() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![workspace(
            1,
            0,
            None::<String>,
            "eDP-1",
        )]));
        let mut events = MockIpc::new();
        let mut spawner = FakeSpawner::default();
        let tree = NoTree;

        let doc = doc_with(
            vec![(
                "eDP-1".into(),
                0,
                WorkspaceRecord {
                    id: 1,
                    name: None,
                    window_ids: vec![],
                },
            )],
            vec![
                ApplicationRecord {
                    app_id: Some("ghostty".into()),
                    launch_command: None,
                    window_ids: vec![],
                },
                ApplicationRecord {
                    app_id: None,
                    launch_command: Some("/usr/bin/ghostty".into()),
                    window_ids: vec![],
                },
            ],
        );

        let report = restore(
            &mut actions,
            &mut events,
            &doc,
            &Config::default(),
            always_exists,
            &mut spawner,
            &tree,
        )
        .unwrap();

        assert_eq!(report.launches.len(), 2);
        assert_eq!(
            report.launches[0].outcome,
            LaunchOutcome::Skipped {
                reason: "no launch command recorded".into()
            }
        );
        assert_eq!(
            report.launches[1].outcome,
            LaunchOutcome::Distributed(DistributeOutcome::Distributed {
                placed: 0,
                total: 0
            }),
            "an app without an app_id can still be launched by process identity"
        );
        assert_eq!(spawner.specs.len(), 1);
        assert_eq!(spawner.specs[0].command, ["/usr/bin/ghostty"]);
    }

    #[test]
    fn restore_reports_workspaces_it_cannot_map_or_create() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![workspace(
            1,
            1,
            Some("other"),
            "eDP-1",
        )]));
        let mut events = MockIpc::new();
        let doc = doc_with(
            vec![(
                "eDP-1".into(),
                0,
                WorkspaceRecord {
                    id: 2,
                    name: Some("ghost".into()),
                    window_ids: vec![],
                },
            )],
            Vec::new(),
        );

        let report = run_restore(
            &mut actions,
            &mut events,
            &doc,
            &Config::default(),
            always_exists,
        )
        .unwrap();

        assert_eq!(report.unmapped_workspaces, vec!["eDP-1/ghost".to_string()]);
    }

    #[test]
    fn window_proportion_is_working_area_fraction() {
        let mut doc = doc_with(Vec::new(), Vec::new());
        mark_ghostty(&mut doc, 40, 1);
        doc.workspaces.insert(
            "eDP-1".into(),
            HashMap::from([(
                0,
                WorkspaceRecord {
                    id: 1,
                    name: None,
                    window_ids: vec![40],
                },
            )]),
        );

        let mapping = WorkspaceMapping {
            live: HashMap::from([(1, 42)]),
            actions: 0,
        };
        let placement = placement_for(&doc, 40, &all_connected(), &mapping)
            .expect("placement for recorded window");

        assert!(matches!(placement.workspace, WorkspaceReferenceArg::Id(42)));
        // Use an 800x600 window on a 1920x1200 output at logical scale 1.0.
        let (w, h) = placement.size.expect("a size is recorded");
        assert_eq!(w, 800.0 / 1920.0);
        assert_eq!(h, 600.0 / 1200.0);
    }

    fn config_with(entries: &[(&str, &[&str])]) -> Config {
        Config {
            applications: entries
                .iter()
                .map(|(key, command)| {
                    (
                        key.to_string(),
                        nirivana_config::ApplicationConfig {
                            command: Some(command.iter().map(|arg| arg.to_string()).collect()),
                            policy: Policy::Single,
                            cwd: None,
                            env: HashMap::new(),
                        },
                    )
                })
                .collect(),
            presets: Vec::new(),
            restore_timeout_secs: 30,
            snapshot_interval_secs: 300,
        }
    }

    fn policy_config(app_id: &str, policy: Policy, command: &[&str]) -> Config {
        let mut config = Config::default();
        config.applications.insert(
            app_id.to_string(),
            ApplicationConfig {
                command: Some(command.iter().map(|arg| arg.to_string()).collect()),
                policy,
                cwd: None,
                env: HashMap::new(),
            },
        );
        config
    }

    #[test]
    fn session_policy_skips_when_app_is_running() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![workspace(
            1,
            0,
            Some("meta"),
            "eDP-1",
        )]));
        actions.reply(Response::Windows(vec![window(
            9,
            "firefox",
            Some(10),
            Some(1),
        )]));
        let mut events = MockIpc::new();
        let mut spawner = FakeSpawner::default();
        let tree = NoTree;
        let doc = doc_with(
            vec![(
                "eDP-1".into(),
                0,
                WorkspaceRecord {
                    id: 1,
                    name: Some("meta".into()),
                    window_ids: vec![],
                },
            )],
            vec![ApplicationRecord {
                app_id: Some("firefox".into()),
                launch_command: Some("/usr/bin/firefox".into()),
                window_ids: vec![],
            }],
        );

        let report = restore(
            &mut actions,
            &mut events,
            &doc,
            &policy_config("firefox", Policy::Session, &["firefox"]),
            always_exists,
            &mut spawner,
            &tree,
        )
        .unwrap();

        assert_eq!(
            report.launches[0].outcome,
            LaunchOutcome::Skipped {
                reason: "already running".into()
            }
        );
        assert!(spawner.specs.is_empty());
    }

    #[test]
    fn session_policy_launches_when_not_running() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![workspace(
            1,
            0,
            Some("meta"),
            "eDP-1",
        )]));
        actions.reply(Response::Windows(vec![]));
        let mut events = MockIpc::new();
        let mut spawner = FakeSpawner::default();
        let tree = NoTree;
        let doc = doc_with(
            vec![(
                "eDP-1".into(),
                0,
                WorkspaceRecord {
                    id: 1,
                    name: Some("meta".into()),
                    window_ids: vec![],
                },
            )],
            vec![ApplicationRecord {
                app_id: Some("firefox".into()),
                launch_command: Some("/usr/bin/firefox".into()),
                window_ids: vec![],
            }],
        );

        let report = restore(
            &mut actions,
            &mut events,
            &doc,
            &policy_config("firefox", Policy::Session, &["firefox"]),
            always_exists,
            &mut spawner,
            &tree,
        )
        .unwrap();

        assert_eq!(report.launches[0].outcome, LaunchOutcome::Launched);
        assert_eq!(spawner.specs.len(), 1);
        assert_eq!(spawner.specs[0].command, ["firefox"]);
    }

    #[test]
    fn ignore_policy_does_not_launch() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![workspace(
            1,
            0,
            Some("meta"),
            "eDP-1",
        )]));
        let mut events = MockIpc::new();
        let mut spawner = FakeSpawner::default();
        let tree = NoTree;
        let doc = doc_with(
            vec![(
                "eDP-1".into(),
                0,
                WorkspaceRecord {
                    id: 1,
                    name: Some("meta".into()),
                    window_ids: vec![],
                },
            )],
            vec![ApplicationRecord {
                app_id: Some("bitwarden".into()),
                launch_command: Some("/usr/bin/bitwarden".into()),
                window_ids: vec![],
            }],
        );

        let report = restore(
            &mut actions,
            &mut events,
            &doc,
            &policy_config("bitwarden", Policy::Ignore, &["bitwarden"]),
            always_exists,
            &mut spawner,
            &tree,
        )
        .unwrap();

        assert_eq!(
            report.launches[0].outcome,
            LaunchOutcome::Skipped {
                reason: "policy is ignore".into()
            }
        );
        assert!(spawner.specs.is_empty());
    }

    #[test]
    fn per_window_policy_launches_once_per_window() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![workspace(
            1,
            0,
            None::<String>,
            "eDP-1",
        )]));
        let mut events = MockIpc::new();
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(1),
        )));
        events.event(window_opened_or_changed(window(
            41,
            "ghostty",
            Some(10),
            Some(1),
        )));
        let mut spawner = FakeSpawner::default();
        let tree = NoTree;
        let mut doc = doc_with(
            vec![(
                "eDP-1".into(),
                0,
                WorkspaceRecord {
                    id: 1,
                    name: None,
                    window_ids: vec![40, 41],
                },
            )],
            vec![ApplicationRecord {
                app_id: Some("ghostty".into()),
                launch_command: Some("/usr/bin/ghostty".into()),
                window_ids: vec![40, 41],
            }],
        );
        mark_ghostty(&mut doc, 40, 1);
        mark_ghostty(&mut doc, 41, 1);

        let report = restore(
            &mut actions,
            &mut events,
            &doc,
            &policy_config("ghostty", Policy::PerWindow, &["ghostty"]),
            always_exists,
            &mut spawner,
            &tree,
        )
        .unwrap();

        assert_eq!(
            report.launches[0].outcome,
            LaunchOutcome::Distributed(DistributeOutcome::Distributed {
                placed: 2,
                total: 2
            })
        );
        assert_eq!(spawner.specs.len(), 2);
    }

    #[test]
    fn app_config_cwd_and_env_reach_the_spawner() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![workspace(
            1,
            0,
            None::<String>,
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
        let tree = NoTree;
        let mut doc = doc_with(
            vec![(
                "eDP-1".into(),
                0,
                WorkspaceRecord {
                    id: 1,
                    name: None,
                    window_ids: vec![40],
                },
            )],
            vec![ApplicationRecord {
                app_id: Some("ghostty".into()),
                launch_command: Some("/old/ghostty".into()),
                window_ids: vec![40],
            }],
        );
        mark_ghostty(&mut doc, 40, 1);
        let mut config = Config::default();
        config.applications.insert(
            "ghostty".into(),
            ApplicationConfig {
                command: Some(vec![
                    "ghostty".into(),
                    "--config".into(),
                    "/tmp/ghostty".into(),
                ]),
                policy: Policy::Single,
                cwd: Some("/tmp".into()),
                env: HashMap::from([("FOO".into(), "bar".into())]),
            },
        );

        let report = restore(
            &mut actions,
            &mut events,
            &doc,
            &config,
            always_exists,
            &mut spawner,
            &tree,
        )
        .unwrap();

        assert!(matches!(
            report.launches[0].outcome,
            LaunchOutcome::Distributed(DistributeOutcome::Distributed {
                placed: 1,
                total: 1
            })
        ));
        assert_eq!(
            spawner.specs[0].cwd.as_deref(),
            Some(PathBuf::from("/tmp").as_path())
        );
        assert_eq!(spawner.specs[0].env["FOO"], "bar");
        assert_eq!(
            spawner.specs[0].command,
            ["ghostty", "--config", "/tmp/ghostty"]
        );
    }

    #[test]
    fn pid_identity_takes_precedence_over_app_id() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        events.subscribe().unwrap();
        events.event(window_opened_or_changed(window(
            40,
            "other",
            Some(10),
            Some(1),
        )));
        events.event(window_opened_or_changed(window(
            41,
            "ghostty",
            Some(20),
            Some(1),
        )));
        let mut spawner = FakeSpawner::default();
        let tree = PidTree(HashSet::from([10]));
        let mut seen = HashSet::new();

        let outcome = spawn_and_distribute(
            &mut actions,
            &mut events,
            &launch(placements(&[3, 5])),
            test_timeout(),
            &mut spawner,
            &tree,
            &mut seen,
        )
        .unwrap();

        assert_eq!(
            outcome,
            DistributeOutcome::Distributed {
                placed: 2,
                total: 2
            }
        );
        let requests = actions.requests();
        assert!(matches!(
            &requests[0],
            Request::Action(Action::MoveWindowToWorkspace {
                window_id: Some(40),
                reference: WorkspaceReferenceArg::Index(3),
                ..
            })
        ));
        assert!(matches!(
            &requests[3],
            Request::Action(Action::MoveWindowToWorkspace {
                window_id: Some(41),
                reference: WorkspaceReferenceArg::Index(5),
                ..
            })
        ));
    }

    #[test]
    fn restore_launches_configured_override_not_inferred_command() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![workspace(
            1,
            0,
            None::<String>,
            "eDP-1",
        )]));
        let mut events = MockIpc::new();
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(1),
        )));

        let mut doc = doc_with(
            vec![(
                "eDP-1".into(),
                0,
                WorkspaceRecord {
                    id: 1,
                    name: None,
                    window_ids: vec![40],
                },
            )],
            vec![ApplicationRecord {
                app_id: Some("ghostty".into()),
                launch_command: Some("/old/path/ghostty".into()),
                window_ids: vec![40],
            }],
        );
        mark_ghostty(&mut doc, 40, 1);
        let config = config_with(&[("ghostty", &["ghostty", "--config", "/new/config.toml"])]);
        let mut spawner = FakeSpawner::default();
        let tree = NoTree;

        let report = restore(
            &mut actions,
            &mut events,
            &doc,
            &config,
            always_exists,
            &mut spawner,
            &tree,
        )
        .unwrap();

        assert!(matches!(
            &report.launches[0].outcome,
            LaunchOutcome::Distributed(DistributeOutcome::Distributed {
                placed: 1,
                total: 1
            })
        ));
        assert_eq!(
            report.launches[0].command.as_deref(),
            Some("ghostty --config /new/config.toml"),
            "the configured override is reported as the launched command"
        );
        assert_eq!(
            spawner.specs[0].command,
            ["ghostty", "--config", "/new/config.toml"],
            "the launched argv carries the override, not the inferred path"
        );
    }

    #[test]
    fn restore_skips_application_whose_executable_is_gone() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![workspace(
            1,
            0,
            None::<String>,
            "eDP-1",
        )]));
        let mut events = MockIpc::new();

        let doc = doc_with(
            vec![(
                "eDP-1".into(),
                0,
                WorkspaceRecord {
                    id: 1,
                    name: None,
                    window_ids: vec![],
                },
            )],
            vec![
                ApplicationRecord {
                    app_id: Some("ghostty".into()),
                    launch_command: Some("/nix/store/gone-1/bin/ghostty".into()),
                    window_ids: vec![],
                },
                ApplicationRecord {
                    app_id: Some("firefox".into()),
                    launch_command: Some("/nix/store/present-1/bin/firefox".into()),
                    window_ids: vec![],
                },
            ],
        );

        let mut spawner = FakeSpawner::default();
        let tree = NoTree;
        let report = restore(
            &mut actions,
            &mut events,
            &doc,
            &Config::default(),
            |exe| exe.contains("present"),
            &mut spawner,
            &tree,
        )
        .unwrap();

        assert_eq!(report.launches.len(), 2);
        assert_eq!(
            report.launches[0].outcome,
            LaunchOutcome::Skipped {
                reason: "launch command no longer exists: /nix/store/gone-1/bin/ghostty".into()
            }
        );
        assert!(matches!(
            report.launches[1].outcome,
            LaunchOutcome::Distributed(DistributeOutcome::Distributed {
                placed: 0,
                total: 0
            })
        ));
        // Only the existing executable's application was spawned.
        assert_eq!(spawner.specs.len(), 1);
        assert_eq!(
            spawner.specs[0].command,
            ["/nix/store/present-1/bin/firefox"]
        );
    }

    #[test]
    fn restore_applies_override_then_checks_existence() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![workspace(
            1,
            0,
            None::<String>,
            "eDP-1",
        )]));
        let mut events = MockIpc::new();

        let doc = doc_with(
            vec![(
                "eDP-1".into(),
                0,
                WorkspaceRecord {
                    id: 1,
                    name: None,
                    window_ids: vec![],
                },
            )],
            vec![ApplicationRecord {
                app_id: Some("gateway".into()),
                launch_command: Some("/nix/store/gone-1/bin/gateway".into()),
                window_ids: vec![],
            }],
        );
        // The override points at an existing executable, replacing the stale one.
        let config = config_with(&[("gateway", &["/nix/store/present-1/bin/gateway"])]);

        let report = run_restore(&mut actions, &mut events, &doc, &config, |exe| {
            exe.contains("present")
        })
        .unwrap();

        assert!(matches!(
            report.launches[0].outcome,
            LaunchOutcome::Distributed(DistributeOutcome::Distributed {
                placed: 0,
                total: 0
            })
        ));
    }

    #[test]
    fn abandons_launch_that_never_yields_windows_within_timeout() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        events.subscribe().unwrap();
        events.stays_open();

        let outcome = run_distribute(
            &mut actions,
            &mut events,
            &launch(placements(&[3, 5])),
            Duration::from_millis(10),
        )
        .unwrap();

        assert_eq!(
            outcome,
            DistributeOutcome::TimedOut {
                placed: 0,
                total: 2
            }
        );
    }

    #[test]
    fn timeout_counts_windows_already_placed() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        events.subscribe().unwrap();
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(1),
        )));
        events.stays_open();

        // One window arrives for two placements. The deadline then passes.
        let outcome = run_distribute(
            &mut actions,
            &mut events,
            &launch(placements(&[3, 5])),
            Duration::from_millis(10),
        )
        .unwrap();

        assert_eq!(
            outcome,
            DistributeOutcome::TimedOut {
                placed: 1,
                total: 2
            }
        );
    }

    #[test]
    fn restore_reports_disconnected_output_workspaces_and_skips_them() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![workspace(
            1,
            0,
            None::<String>,
            "eDP-1",
        )]));
        let mut events = MockIpc::new();

        // The recorded layout has a workspace on a disconnected output. Restore
        // must skip and report it instead of guessing another output.
        let mut doc = doc_with(
            vec![
                (
                    "eDP-1".into(),
                    0,
                    WorkspaceRecord {
                        id: 1,
                        name: None,
                        window_ids: vec![],
                    },
                ),
                (
                    "HDMI-A-1".into(),
                    0,
                    WorkspaceRecord {
                        id: 2,
                        name: None,
                        window_ids: vec![50],
                    },
                ),
            ],
            vec![ApplicationRecord {
                app_id: Some("ghostty".into()),
                launch_command: Some("/usr/bin/ghostty".into()),
                window_ids: vec![50],
            }],
        );
        mark_ghostty(&mut doc, 50, 2);

        let report = run_restore(
            &mut actions,
            &mut events,
            &doc,
            &Config::default(),
            always_exists,
        )
        .unwrap();

        assert_eq!(report.skipped_workspaces, vec!["HDMI-A-1/2".to_string()]);
        assert!(
            report
                .launches
                .iter()
                .all(|l| matches!(l.outcome, LaunchOutcome::Distributed(_))),
            "the app still launches; only the missing-output placement is dropped"
        );
        // No reconstruction action targets the disconnected output.
        assert!(
            actions
                .requests()
                .iter()
                .all(|r| !matches!(r, Request::Action(Action::MoveWorkspaceToMonitor { .. }))),
            "no workspace should be moved to a disconnected output"
        );
        // No window is moved to the disconnected output's workspace.
        assert!(
            actions.requests().iter().all(|r| {
                !matches!(
                    r,
                    Request::Action(Action::MoveWindowToWorkspace {
                        reference: WorkspaceReferenceArg::Id(2),
                        ..
                    })
                )
            }),
            "no window should be placed on the disconnected output's workspace"
        );
    }

    #[test]
    fn shared_app_id_assigns_windows_fifo_across_records() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![
            workspace(1, 0, None::<String>, "eDP-1"),
            workspace(2, 1, None::<String>, "eDP-1"),
        ]));
        let mut events = MockIpc::new();
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(1),
        )));
        events.event(window_opened_or_changed(window(
            41,
            "ghostty",
            Some(10),
            Some(2),
        )));

        // Two records share app_id "ghostty". The first new window belongs to
        // the oldest pending record in FIFO order. See EC-002.
        let mut doc = doc_with(
            vec![
                (
                    "eDP-1".into(),
                    0,
                    WorkspaceRecord {
                        id: 1,
                        name: None,
                        window_ids: vec![40],
                    },
                ),
                (
                    "eDP-1".into(),
                    1,
                    WorkspaceRecord {
                        id: 2,
                        name: None,
                        window_ids: vec![41],
                    },
                ),
            ],
            vec![
                ApplicationRecord {
                    app_id: Some("ghostty".into()),
                    launch_command: Some("/usr/bin/ghostty".into()),
                    window_ids: vec![40],
                },
                ApplicationRecord {
                    app_id: Some("ghostty".into()),
                    launch_command: Some("/usr/bin/ghostty".into()),
                    window_ids: vec![41],
                },
            ],
        );
        mark_ghostty(&mut doc, 40, 1);
        mark_ghostty(&mut doc, 41, 2);

        let report = run_restore(
            &mut actions,
            &mut events,
            &doc,
            &Config::default(),
            always_exists,
        )
        .unwrap();

        assert_eq!(report.launches.len(), 2);
        for launch in &report.launches {
            assert!(matches!(
                &launch.outcome,
                LaunchOutcome::Distributed(DistributeOutcome::Distributed {
                    placed: 1,
                    total: 1
                })
            ));
        }
        let moves: Vec<_> = actions
            .requests()
            .iter()
            .filter_map(|r| match r {
                Request::Action(Action::MoveWindowToWorkspace {
                    window_id,
                    reference,
                    ..
                }) => Some((*window_id, reference.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(moves[0].1, WorkspaceReferenceArg::Id(1));
        assert_eq!(moves[1].1, WorkspaceReferenceArg::Id(2));
    }

    #[test]
    fn single_instance_shortfall_is_reported_and_restore_continues() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![
            workspace(1, 0, None::<String>, "eDP-1"),
            workspace(2, 1, None::<String>, "eDP-1"),
        ]));
        let mut events = MockIpc::new();
        // The single-instance app opens only one of its two recorded windows.
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(1),
        )));

        let mut doc = doc_with(
            vec![
                (
                    "eDP-1".into(),
                    0,
                    WorkspaceRecord {
                        id: 1,
                        name: None,
                        window_ids: vec![40],
                    },
                ),
                (
                    "eDP-1".into(),
                    1,
                    WorkspaceRecord {
                        id: 2,
                        name: None,
                        window_ids: vec![41],
                    },
                ),
            ],
            vec![
                ApplicationRecord {
                    app_id: Some("ghostty".into()),
                    launch_command: Some("/usr/bin/ghostty".into()),
                    window_ids: vec![40, 41],
                },
                ApplicationRecord {
                    app_id: Some("zed".into()),
                    launch_command: Some("/usr/bin/zed".into()),
                    window_ids: vec![],
                },
            ],
        );
        mark_ghostty(&mut doc, 40, 1);
        mark_ghostty(&mut doc, 41, 2);

        let mut spawner = FakeSpawner::default();
        let tree = NoTree;
        let report = restore(
            &mut actions,
            &mut events,
            &doc,
            &Config::default(),
            always_exists,
            &mut spawner,
            &tree,
        )
        .unwrap();

        assert_eq!(report.launches.len(), 2);
        assert!(matches!(
            &report.launches[0].outcome,
            LaunchOutcome::Distributed(DistributeOutcome::StreamEnded {
                placed: 1,
                total: 2
            })
        ));
        assert!(matches!(
            &report.launches[1].outcome,
            LaunchOutcome::Distributed(DistributeOutcome::Distributed {
                placed: 0,
                total: 0
            })
        ));
        assert_eq!(
            spawner.specs.len(),
            2,
            "restore continues to the next application"
        );
    }

    #[test]
    fn restore_continues_when_a_spawn_or_place_request_fails() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![workspace(
            1,
            0,
            None::<String>,
            "eDP-1",
        )]));
        let mut events = MockIpc::new();
        let mut spawner = FakeSpawner {
            failures: 1,
            ..FakeSpawner::default()
        };
        let tree = NoTree;

        let doc = doc_with(
            vec![(
                "eDP-1".into(),
                0,
                WorkspaceRecord {
                    id: 1,
                    name: None,
                    window_ids: vec![],
                },
            )],
            vec![
                ApplicationRecord {
                    app_id: Some("ghostty".into()),
                    launch_command: Some("/usr/bin/ghostty".into()),
                    window_ids: vec![],
                },
                ApplicationRecord {
                    app_id: Some("zed".into()),
                    launch_command: Some("/usr/bin/zed".into()),
                    window_ids: vec![],
                },
            ],
        );

        let report = restore(
            &mut actions,
            &mut events,
            &doc,
            &Config::default(),
            always_exists,
            &mut spawner,
            &tree,
        )
        .unwrap();

        assert!(matches!(
            &report.launches[0].outcome,
            LaunchOutcome::Failed { reason } if reason.contains("spawn rejected")
        ));
        assert!(matches!(
            &report.launches[1].outcome,
            LaunchOutcome::Distributed(_)
        ));
        assert_eq!(
            spawner.specs.len(),
            2,
            "a failed launch does not abort the restore"
        );
    }

    #[test]
    fn restore_timeout_from_config_is_used() {
        let mut actions = MockIpc::new();
        reply_outputs(&mut actions, &["eDP-1"]);
        actions.reply(Response::Workspaces(vec![workspace(
            1,
            0,
            None::<String>,
            "eDP-1",
        )]));
        let mut events = MockIpc::new();

        let mut doc = doc_with(
            vec![(
                "eDP-1".into(),
                0,
                WorkspaceRecord {
                    id: 1,
                    name: None,
                    window_ids: vec![40],
                },
            )],
            vec![ApplicationRecord {
                app_id: Some("ghostty".into()),
                launch_command: Some("/usr/bin/ghostty".into()),
                window_ids: vec![40],
            }],
        );
        mark_ghostty(&mut doc, 40, 1);
        let config = Config {
            restore_timeout_secs: 0,
            ..Config::default()
        };

        let report = run_restore(&mut actions, &mut events, &doc, &config, always_exists).unwrap();

        assert!(matches!(
            &report.launches[0].outcome,
            LaunchOutcome::Distributed(DistributeOutcome::TimedOut {
                placed: 0,
                total: 1
            })
        ));
    }
}
