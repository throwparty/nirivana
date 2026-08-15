//! Single-application restore spike.
//!
//! The smallest demonstrable restore: spawn one application via
//! [`Request::Action`], watch the event stream for its window, move it to a
//! target existing workspace with `focus: false`, and apply the recorded size
//! as a proportion of the working area (FR-005). Driven from a hand-written
//! [`Placement`] rather than the full pipeline (T-008); the window matcher is
//! replaced by FIFO matching in T-009.

use nirivana_ipc::niri_ipc::{Action, Event, Request, Response, SizeChange, WorkspaceReferenceArg};
use nirivana_ipc::{Error, IpcClient};

/// A hand-written placement record for a single application window.
#[derive(Debug, Clone)]
pub struct Placement {
    /// The app_id of the window to place.
    pub app_id: String,
    /// Command to spawn, in `Spawn` argv form.
    pub command: Vec<String>,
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

/// Outcome of placing a single application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaceOutcome {
    /// The window appeared and was placed on its workspace, sized.
    Placed { window_id: u64 },
    /// The event stream ended before the window appeared.
    StreamEnded,
}

/// Spawn `placement.command` and place the matching window.
///
/// `actions` stays in request mode for the Spawn/move/size requests; `events`
/// is a second connection dedicated to the event stream (niri stops reading
/// further requests once the stream is requested). The focused workspace never
/// changes because the move is issued with `focus: false`.
pub fn spawn_and_place(
    actions: &mut impl IpcClient,
    events: &mut impl IpcClient,
    placement: &Placement,
) -> Result<PlaceOutcome, Error> {
    let window = spawn_and_wait(actions, events, &placement.command, &placement.app_id)?;
    let window = match window {
        Some(window) => window,
        None => return Ok(PlaceOutcome::StreamEnded),
    };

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

    Ok(PlaceOutcome::Placed {
        window_id: window.id,
    })
}

/// Spawn the command, then return the first window event matching `app_id`.
fn spawn_and_wait(
    actions: &mut impl IpcClient,
    events: &mut impl IpcClient,
    command: &[String],
    app_id: &str,
) -> Result<Option<niri_ipc::Window>, Error> {
    match actions.request(Request::Action(Action::Spawn {
        command: command.to_vec(),
    }))? {
        Response::Handled => {}
        other => {
            return Err(Error::Niri(format!(
                "unexpected response to Spawn: {other:?}"
            )))
        }
    }

    loop {
        match events.next_event()? {
            Some(Event::WindowOpenedOrChanged { window })
                if window.app_id.as_deref() == Some(app_id) =>
            {
                return Ok(Some(window));
            }
            Some(_) => continue,
            None => return Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nirivana_ipc::niri_ipc::Request;
    use nirivana_testkit::fixtures::{window, window_closed, window_opened_or_changed};
    use nirivana_testkit::mock::MockIpc;

    fn placement() -> Placement {
        Placement {
            app_id: "ghostty".into(),
            command: vec!["ghostty".into()],
            workspace: WorkspaceReferenceArg::Index(3),
            size: Some((0.5, 0.5)),
        }
    }

    #[test]
    fn spawns_and_places_window_on_target_workspace_sized() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        events.subscribe().unwrap();
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(1),
        )));

        let outcome = spawn_and_place(&mut actions, &mut events, &placement()).unwrap();

        assert_eq!(outcome, PlaceOutcome::Placed { window_id: 40 });
        let requests = actions.requests();
        assert!(matches!(
            &requests[0],
            Request::Action(Action::Spawn { command })
                if command == &["ghostty".to_string()]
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
    fn ignores_unrelated_windows_and_closed_events() {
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
            41,
            "ghostty",
            Some(10),
            Some(1),
        )));

        let outcome = spawn_and_place(&mut actions, &mut events, &placement()).unwrap();

        assert_eq!(outcome, PlaceOutcome::Placed { window_id: 41 });
        let requests = actions.requests();
        assert_eq!(requests.len(), 4, "one Spawn plus move plus two sizes");
        assert!(matches!(
            &requests[1],
            Request::Action(Action::MoveWindowToWorkspace {
                window_id: Some(41),
                ..
            })
        ));
    }

    #[test]
    fn reports_stream_end_when_window_never_appears() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        events.subscribe().unwrap();
        events.event(window_opened_or_changed(window(
            1,
            "firefox",
            Some(20),
            Some(1),
        )));

        let outcome = spawn_and_place(&mut actions, &mut events, &placement()).unwrap();

        assert_eq!(outcome, PlaceOutcome::StreamEnded);
        assert_eq!(actions.requests().len(), 1, "only the Spawn was issued");
    }

    #[test]
    fn no_size_no_size_requests() {
        let mut actions = MockIpc::new();
        let mut events = MockIpc::new();
        events.subscribe().unwrap();
        events.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(1),
        )));

        let mut placement = placement();
        placement.size = None;
        let outcome = spawn_and_place(&mut actions, &mut events, &placement).unwrap();

        assert_eq!(outcome, PlaceOutcome::Placed { window_id: 40 });
        let requests = actions.requests();
        assert_eq!(requests.len(), 2, "Spawn plus move, no size requests");
    }
}
