//! Restore pipeline primitives.
//!
//! A [`Launch`] is one application command plus the recorded placements of its
//! windows, in capture order. [`spawn_and_distribute`] spawns the command once
//! and matches appearing windows to placements FIFO by `app_id` (FR-006,
//! T-009): the first window with the matching app_id takes the first recorded
//! placement, the second takes the second, and so on. Each window is moved with
//! `focus: false` and sized as a proportion of the working area.

use nirivana_ipc::niri_ipc::{Action, Event, Request, Response, SizeChange, WorkspaceReferenceArg};
use nirivana_ipc::{Error, IpcClient};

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

#[cfg(test)]
mod tests {
    use super::*;
    use nirivana_ipc::niri_ipc::Request;
    use nirivana_testkit::fixtures::{window, window_closed, window_opened_or_changed};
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
}
