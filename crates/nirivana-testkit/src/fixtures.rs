//! Builder helpers for window, workspace, output, and event state.

use nirivana_ipc::niri_ipc::{
    Event, LogicalOutput, Mode, Output, Timestamp, Window, WindowLayout, Workspace,
};

/// Build a tiled window with the given id, app, and workspace.
pub fn window(
    id: u64,
    app_id: impl Into<String>,
    pid: Option<i32>,
    workspace_id: Option<u64>,
) -> Window {
    Window {
        id,
        title: Some(format!("window {id}")),
        app_id: Some(app_id.into()),
        pid,
        workspace_id,
        is_focused: false,
        is_floating: false,
        is_urgent: false,
        layout: tiled_layout(Some((1, 1))),
        focus_timestamp: None,
    }
}

/// Build a floating window at a specific tile position.
pub fn floating_window(id: u64, app_id: impl Into<String>, pos: (f64, f64)) -> Window {
    Window {
        id,
        title: Some(format!("window {id}")),
        app_id: Some(app_id.into()),
        pid: Some(1000 + id as i32),
        workspace_id: Some(1),
        is_focused: false,
        is_floating: true,
        is_urgent: false,
        layout: floating_layout(pos),
        focus_timestamp: None,
    }
}

/// A tiled layout for the given position in the scrolling layout.
pub fn tiled_layout(pos: Option<(usize, usize)>) -> WindowLayout {
    WindowLayout {
        pos_in_scrolling_layout: pos,
        tile_size: (800.0, 600.0),
        window_size: (800, 600),
        tile_pos_in_workspace_view: None,
        window_offset_in_tile: (0.0, 0.0),
    }
}

/// A floating layout at the given tile position in the workspace view.
pub fn floating_layout(pos: (f64, f64)) -> WindowLayout {
    WindowLayout {
        pos_in_scrolling_layout: None,
        tile_size: (400.0, 300.0),
        window_size: (400, 300),
        tile_pos_in_workspace_view: Some(pos),
        window_offset_in_tile: (0.0, 0.0),
    }
}

/// Build a workspace with the given id, per-output index, name, and output.
pub fn workspace(id: u64, idx: u8, name: Option<impl Into<String>>, output: &str) -> Workspace {
    Workspace {
        id,
        idx,
        name: name.map(Into::into),
        output: Some(output.into()),
        is_urgent: false,
        is_active: false,
        is_focused: false,
        active_window_id: None,
    }
}

/// Build a connected output with the given name.
pub fn output(name: &str) -> Output {
    Output {
        name: name.into(),
        make: "fixture".into(),
        model: "fixture".into(),
        serial: None,
        physical_size: Some((300, 190)),
        modes: vec![Mode {
            width: 1920,
            height: 1200,
            refresh_rate: 60003,
            is_preferred: true,
        }],
        current_mode: Some(0),
        is_custom_mode: false,
        vrr_supported: true,
        vrr_enabled: false,
        max_bpc: None,
        logical: Some(LogicalOutput {
            x: 0,
            y: 0,
            width: 1920,
            height: 1200,
            scale: 1.0,
            transform: nirivana_ipc::niri_ipc::Transform::Normal,
        }),
    }
}

/// A timestamp for a focused window.
pub fn timestamp(secs: u64) -> Timestamp {
    Timestamp { secs, nanos: 0 }
}

/// A full-state `WorkspacesChanged` event.
pub fn workspaces_changed(workspaces: Vec<Workspace>) -> Event {
    Event::WorkspacesChanged { workspaces }
}

/// A full-state `WindowsChanged` event.
pub fn windows_changed(windows: Vec<Window>) -> Event {
    Event::WindowsChanged { windows }
}

/// A `WindowOpenedOrChanged` event for a single window.
pub fn window_opened_or_changed(window: Window) -> Event {
    Event::WindowOpenedOrChanged { window }
}

/// A `WindowClosed` event for a single window id.
pub fn window_closed(id: u64) -> Event {
    Event::WindowClosed { id }
}

/// A `WindowFocusChanged` event for a window id.
pub fn window_focus_changed(id: u64) -> Event {
    Event::WindowFocusChanged { id: Some(id) }
}

/// A `WorkspaceActivated` event.
pub fn workspace_activated(id: u64, focused: bool) -> Event {
    Event::WorkspaceActivated { id, focused }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MockIpc;
    use nirivana_ipc::IpcClient;

    #[test]
    fn fixtures_express_t001_state_shapes() {
        let out = output("eDP-1");
        assert_eq!(out.name, "eDP-1");
        assert_eq!(out.logical.unwrap().width, 1920);

        let ws = workspace(7, 7, Some("nirivana"), "eDP-1");
        assert_eq!(ws.id, 7);
        assert_eq!(ws.idx, 7);
        assert_eq!(ws.output.as_deref(), Some("eDP-1"));

        let win = window(40, "com.mitchellh.ghostty", Some(4890), Some(7));
        assert_eq!(win.app_id.as_deref(), Some("com.mitchellh.ghostty"));
        assert!(matches!(win.layout.pos_in_scrolling_layout, Some((1, 1))));
    }

    #[test]
    fn fixtures_express_t002_event_sequence() {
        let mut mock = MockIpc::new();
        mock.subscribe().unwrap();

        mock.event(workspaces_changed(vec![
            workspace(1, 1, Some("meta"), "eDP-1"),
            workspace(7, 7, Some("nirivana"), "eDP-1"),
        ]));
        mock.event(windows_changed(vec![window(
            40,
            "ghostty",
            Some(1),
            Some(7),
        )]));
        mock.event(window_opened_or_changed(window(
            61,
            "ghostty",
            Some(1),
            Some(7),
        )));
        mock.event(window_closed(61));

        assert!(matches!(
            mock.next_event().unwrap(),
            Some(Event::WorkspacesChanged { .. })
        ));
        assert!(matches!(
            mock.next_event().unwrap(),
            Some(Event::WindowsChanged { .. })
        ));
        assert!(matches!(
            mock.next_event().unwrap(),
            Some(Event::WindowOpenedOrChanged { .. })
        ));
        assert!(matches!(
            mock.next_event().unwrap(),
            Some(Event::WindowClosed { .. })
        ));
        assert!(mock.next_event().unwrap().is_none());
    }
}
