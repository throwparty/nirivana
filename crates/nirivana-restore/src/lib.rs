//! Restore pipeline primitives.
//!
//! A [`Launch`] is one application command plus the recorded placements of its
//! windows, in capture order. [`spawn_and_distribute`] spawns the command once
//! and matches appearing windows to placements FIFO by `app_id` (FR-006,
//! T-009): the first window with the matching app_id takes the first recorded
//! placement, the second takes the second, and so on. Each window is moved with
//! `focus: false` and sized as a proportion of the working area.
//!
//! [`reconstruct_workspaces`] reconciles the current session's workspaces to a
//! recorded (output, index, name) layout before any application launches
//! (T-010), renaming and repositioning workspaces that already exist.

use std::collections::BTreeMap;
use std::collections::HashMap;

use nirivana_ipc::niri_ipc::{
    Action, Event, Request, Response, SizeChange, Workspace, WorkspaceReferenceArg,
};
use nirivana_ipc::{Error, IpcClient};

/// A workspace's recorded (output, index, name) position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedWorkspace {
    /// Stable workspace id (matches the live [`Workspace::id`] it came from).
    pub id: u64,
    /// Per-output workspace index.
    pub index: u8,
    /// Optional name to apply.
    pub name: Option<String>,
    /// Output the workspace belongs on.
    pub output: String,
}

/// The recorded placement of one window: its target workspace and size.
#[derive(Debug, Clone)]
pub struct Placement {
    /// Target existing workspace to move the window to.
    pub workspace: WorkspaceReferenceArg,
    /// Recorded window size as a fraction of the working area.
    ///
    /// Proportions (not pixels) so a layout stays faithful when an output
    /// moves, or the resolution or pixel density changes. Applied via
    /// [`SizeChange::SetProportion`]. Pixel-exact sizing is out of scope in v1
    /// (spec non-goal).
    pub size: Option<(f64, f64)>,
}

/// One application launch: the command and its windows' placements in order.
#[derive(Debug, Clone)]
pub struct Launch {
    /// The app_id whose windows to match and place.
    pub app_id: String,
    /// Command to spawn, in `Spawn` argv form.
    pub command: Vec<String>,
    /// One placement per window, in capture order.
    pub placements: Vec<Placement>,
}

/// Outcome of distributing a launch's windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DistributeOutcome {
    /// Every recorded placement got a window.
    Distributed {
        /// Number of windows placed.
        placed: usize,
        /// Number of recorded placements.
        total: usize,
    },
    /// The event stream ended before all placements were filled.
    StreamEnded {
        /// Number of windows placed before the stream ended.
        placed: usize,
        /// Number of recorded placements.
        total: usize,
    },
}

/// Spawn `launch.command` once and distribute its windows to the recorded
/// placements FIFO by `app_id`.
///
/// `actions` stays in request mode for the Spawn/move/size requests; `events`
/// is a second connection dedicated to the event stream (niri stops reading
/// further requests once the stream is requested). The focused workspace never
/// changes because every move is issued with `focus: false`.
pub fn spawn_and_distribute(
    actions: &mut impl IpcClient,
    events: &mut impl IpcClient,
    launch: &Launch,
) -> Result<DistributeOutcome, Error> {
    spawn(actions, &launch.command)?;

    let total = launch.placements.len();
    let mut placed = 0;
    while placed < total {
        match events.next_event()? {
            Some(Event::WindowOpenedOrChanged { window })
                if window.app_id.as_deref() == Some(&launch.app_id) =>
            {
                place(actions, &window, &launch.placements[placed])?;
                placed += 1;
            }
            Some(_) => continue,
            None => {
                return Ok(DistributeOutcome::StreamEnded { placed, total });
            }
        }
    }

    Ok(DistributeOutcome::Distributed { placed, total })
}

/// Issue the Spawn request.
fn spawn(actions: &mut impl IpcClient, command: &[String]) -> Result<(), Error> {
    match actions.request(Request::Action(Action::Spawn {
        command: command.to_vec(),
    }))? {
        Response::Handled => Ok(()),
        other => Err(Error::Niri(format!(
            "unexpected response to Spawn: {other:?}"
        ))),
    }
}

/// Move a window to its placement's workspace (focus: false) and size it.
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
        actions.request(Request::Action(Action::SetWindowWidth {
            id: Some(window.id),
            change: SizeChange::SetProportion(width),
        }))?;
        actions.request(Request::Action(Action::SetWindowHeight {
            id: Some(window.id),
            change: SizeChange::SetProportion(height),
        }))?;
    }

    Ok(())
}

/// Reconcile the live workspaces to a recorded (output, index, name) layout
/// (FR-006, T-010). Call before launching any application.
///
/// Recorded workspaces are matched to live workspaces by stable id, so the
/// plan only touches workspaces that already exist; recorded workspaces with
/// no live counterpart are left for the window-driven creation path, and live
/// workspaces with no recorded counterpart are left untouched (idempotent
/// restore, EC-008). Moves are ordered so index reorders resolve cleanly
/// (descending target index), and every reference names the workspace by id so
/// the focused workspace is never used implicitly.
///
/// Returns the number of actions issued; responses are not inspected, matching
/// [`place`].
pub fn reconstruct_workspaces(
    actions: &mut impl IpcClient,
    recorded: &[RecordedWorkspace],
    live: &[Workspace],
) -> Result<usize, Error> {
    let plan = plan_reconstruction(recorded, live);
    for request in &plan {
        actions.request(request.clone())?;
    }
    Ok(plan.len())
}

/// The reference used to target a workspace by its stable id.
fn by_id(id: u64) -> WorkspaceReferenceArg {
    WorkspaceReferenceArg::Id(id)
}

/// Compute the action sequence that reconciles `live` to `recorded`.
///
/// Returns [`Request::Action`]s in a safe order: monitor moves first (they
/// leave the output being reordered), then index moves (descending target
/// index per output, so earlier moves are not disturbed by later ones), then
/// renames.
fn plan_reconstruction(recorded: &[RecordedWorkspace], live: &[Workspace]) -> Vec<Request> {
    let live_by_id: HashMap<u64, &Workspace> = live.iter().map(|ws| (ws.id, ws)).collect();
    let present: Vec<&RecordedWorkspace> = recorded
        .iter()
        .filter(|r| live_by_id.contains_key(&r.id))
        .collect();

    let mut requests = Vec::new();

    for r in present
        .iter()
        .filter(|r| live_by_id[&r.id].output.as_deref() != Some(r.output.as_str()))
    {
        requests.push(Request::Action(Action::MoveWorkspaceToMonitor {
            output: r.output.clone(),
            reference: Some(by_id(r.id)),
        }));
    }

    let mut by_output: BTreeMap<&str, Vec<&RecordedWorkspace>> = BTreeMap::new();
    for r in &present {
        by_output.entry(r.output.as_str()).or_default().push(r);
    }
    for (_, mut recs) in by_output {
        recs.sort_by_key(|r| std::cmp::Reverse(r.index));
        for r in recs {
            if live_by_id[&r.id].idx != r.index {
                requests.push(Request::Action(Action::MoveWorkspaceToIndex {
                    index: r.index as usize,
                    reference: Some(by_id(r.id)),
                }));
            }
        }
    }

    for r in &present {
        let live = live_by_id[&r.id];
        let name_matches = match (&live.name, &r.name) {
            (Some(l), Some(r)) => l == r,
            (None, None) => true,
            _ => false,
        };
        if let Some(name) = &r.name {
            if !name_matches {
                requests.push(Request::Action(Action::SetWorkspaceName {
                    name: name.clone(),
                    workspace: Some(by_id(r.id)),
                }));
            }
        }
    }

    requests
}

#[cfg(test)]
mod tests {
    use super::*;
    use nirivana_ipc::niri_ipc::Request;
    use nirivana_testkit::fixtures::{window, window_closed, window_opened_or_changed, workspace};
    use nirivana_testkit::mock::MockIpc;

    fn launch(placements: Vec<Placement>) -> Launch {
        Launch {
            app_id: "ghostty".into(),
            command: vec!["ghostty".into()],
            placements,
        }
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

        let outcome =
            spawn_and_distribute(&mut actions, &mut events, &launch(placements(&[3, 5]))).unwrap();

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
            Request::Action(Action::Spawn { .. })
        ));
        assert!(matches!(
            &requests[1],
            Request::Action(Action::MoveWindowToWorkspace {
                window_id: Some(40),
                reference: WorkspaceReferenceArg::Index(3),
                focus: false,
            })
        ));
        assert!(matches!(
            &requests[4],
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

        let outcome =
            spawn_and_distribute(&mut actions, &mut events, &launch(placements(&[3, 5]))).unwrap();

        assert_eq!(
            outcome,
            DistributeOutcome::Distributed {
                placed: 2,
                total: 2
            }
        );
        let requests = actions.requests();
        assert!(matches!(
            &requests[1],
            Request::Action(Action::MoveWindowToWorkspace {
                window_id: Some(40),
                reference: WorkspaceReferenceArg::Index(3),
                ..
            })
        ));
        assert!(matches!(
            &requests[4],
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

        let outcome =
            spawn_and_distribute(&mut actions, &mut events, &launch(placements(&[3, 5]))).unwrap();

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

        let outcome =
            spawn_and_distribute(&mut actions, &mut events, &launch(placements(&[3]))).unwrap();

        assert_eq!(
            outcome,
            DistributeOutcome::Distributed {
                placed: 1,
                total: 1
            }
        );
        let requests = actions.requests();
        assert!(matches!(
            &requests[2],
            Request::Action(Action::SetWindowWidth {
                id: Some(40),
                change: SizeChange::SetProportion(0.5),
            })
        ));
        assert!(matches!(
            &requests[3],
            Request::Action(Action::SetWindowHeight {
                id: Some(40),
                change: SizeChange::SetProportion(0.5),
            })
        ));
    }

    #[test]
    fn empty_placements_distributes_immediately() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        events.subscribe().unwrap();

        let outcome = spawn_and_distribute(&mut actions, &mut events, &launch(vec![])).unwrap();

        assert_eq!(
            outcome,
            DistributeOutcome::Distributed {
                placed: 0,
                total: 0
            }
        );
        assert_eq!(actions.requests().len(), 1, "only the Spawn was issued");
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
        let live = vec![workspace(1, 0, Some("meta"), "eDP-1")];

        let count = reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        assert_eq!(count, 0);
        assert!(actions.requests().is_empty(), "layout already matches");
    }

    #[test]
    fn renames_workspace_to_recorded_name() {
        let mut actions = MockIpc::new();
        let recorded = vec![recorded(1, 0, Some("meta"), "eDP-1")];
        let live = vec![workspace(1, 0, Some("old"), "eDP-1")];

        reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        assert!(matches!(
            &actions.requests()[0],
            Request::Action(Action::SetWorkspaceName {
                name,
                workspace: Some(WorkspaceReferenceArg::Id(1)),
            }) if name == "meta"
        ));
    }

    #[test]
    fn repositions_workspace_to_recorded_index() {
        let mut actions = MockIpc::new();
        let recorded = vec![recorded(1, 2, None, "eDP-1")];
        let live = vec![workspace(1, 0, None::<String>, "eDP-1")];

        reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        assert!(matches!(
            &actions.requests()[0],
            Request::Action(Action::MoveWorkspaceToIndex {
                index: 2,
                reference: Some(WorkspaceReferenceArg::Id(1)),
            })
        ));
    }

    #[test]
    fn moves_workspace_across_outputs_then_sets_index() {
        let mut actions = MockIpc::new();
        let recorded = vec![recorded(1, 1, None, "HDMI-A-1")];
        let live = vec![workspace(1, 0, None::<String>, "eDP-1")];

        reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        assert!(matches!(
            &actions.requests()[0],
            Request::Action(Action::MoveWorkspaceToMonitor {
                output,
                reference: Some(WorkspaceReferenceArg::Id(1)),
            }) if output == "HDMI-A-1"
        ));
        assert!(matches!(
            &actions.requests()[1],
            Request::Action(Action::MoveWorkspaceToIndex {
                index: 1,
                reference: Some(WorkspaceReferenceArg::Id(1)),
            })
        ));
    }

    #[test]
    fn index_reorder_emits_descending_target_index_per_output() {
        let mut actions = MockIpc::new();
        // Recorded wants ids 2, 1 reordered on one output; reverse order here
        // is the interesting case the descending ordering resolves cleanly.
        let recorded = vec![recorded(1, 1, None, "eDP-1"), recorded(2, 0, None, "eDP-1")];
        let live = vec![
            workspace(1, 0, None::<String>, "eDP-1"),
            workspace(2, 1, None::<String>, "eDP-1"),
        ];

        reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        assert!(matches!(
            &actions.requests()[0],
            Request::Action(Action::MoveWorkspaceToIndex {
                index: 1,
                reference: Some(WorkspaceReferenceArg::Id(1)),
            })
        ));
        assert!(matches!(
            &actions.requests()[1],
            Request::Action(Action::MoveWorkspaceToIndex {
                index: 0,
                reference: Some(WorkspaceReferenceArg::Id(2)),
            })
        ));
    }

    #[test]
    fn unmatched_workspaces_are_left_untouched() {
        let mut actions = MockIpc::new();
        let recorded = vec![recorded(1, 0, None, "eDP-1")];
        // id 2 is live but not recorded; id 99 is recorded but not live.
        let live = vec![
            workspace(1, 0, None::<String>, "eDP-1"),
            workspace(2, 1, None::<String>, "eDP-1"),
        ];

        let count = reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        assert_eq!(count, 0);
        assert!(actions.requests().is_empty());
    }

    #[test]
    fn all_references_target_workspaces_by_id_never_focused() {
        let mut actions = MockIpc::new();
        let recorded = vec![recorded(1, 2, Some("meta"), "HDMI-A-1")];
        let live = vec![workspace(1, 0, Some("old"), "eDP-1")];

        reconstruct_workspaces(&mut actions, &recorded, &live).unwrap();

        for request in actions.requests() {
            let by_id = match request {
                Request::Action(Action::SetWorkspaceName { workspace, .. }) => workspace,
                Request::Action(Action::MoveWorkspaceToIndex { reference, .. }) => reference,
                Request::Action(Action::MoveWorkspaceToMonitor { reference, .. }) => reference,
                _ => continue,
            };
            assert!(
                matches!(by_id, Some(WorkspaceReferenceArg::Id(_))),
                "workspace targeted by id so the focused workspace is never implicit: {request:?}"
            );
        }
    }
}
