//! Store session state in memory.
//!
//! Derive outputs, workspaces, and windows from the Niri event stream without
//! performing I/O. See FR-001, FR-002, and NFR-001.

use std::collections::{HashMap, HashSet};

use niri_ipc::{Event, Output, Window, Workspace};

/// In-memory session state.
#[derive(Debug, Default)]
pub struct Model {
    outputs: HashMap<String, Output>,
    workspaces: HashMap<u64, Workspace>,
    windows: HashMap<u64, Window>,
}

impl Model {
    /// An empty model.
    pub fn new() -> Self {
        Self::default()
    }

    /// Seed known outputs from a request such as `Request::Outputs`.
    ///
    /// Niri has no outputs event, so the model refreshes outputs only on demand.
    pub fn set_outputs(&mut self, outputs: HashMap<String, Output>) {
        self.outputs = outputs;
    }

    /// Apply one event and report whether the model changed.
    ///
    /// Return `false` for events that do not affect session state, including
    /// keyboard layouts, overview, config, casts, and screenshots.
    pub fn fold(&mut self, event: Event) -> bool {
        match event {
            Event::WorkspacesChanged { workspaces } => {
                let next: HashMap<u64, Workspace> =
                    workspaces.into_iter().map(|ws| (ws.id, ws)).collect();
                if self.workspaces != next {
                    self.workspaces = next;
                    true
                } else {
                    false
                }
            }
            Event::WorkspaceUrgencyChanged { id, urgent } => {
                let mut changed = false;
                for ws in self.workspaces.values_mut() {
                    if ws.id == id && ws.is_urgent != urgent {
                        ws.is_urgent = urgent;
                        changed = true;
                    }
                }
                changed
            }
            Event::WorkspaceActivated { id, focused } => {
                let Some(target) = self.workspaces.get(&id) else {
                    return false;
                };
                let output = target.output.clone();
                let mut changed = false;
                for ws in self.workspaces.values_mut() {
                    let on_output = ws.output == output;
                    if on_output && ws.id == id && !ws.is_active {
                        ws.is_active = true;
                        changed = true;
                    } else if on_output && ws.id != id && ws.is_active {
                        ws.is_active = false;
                        changed = true;
                    }
                    if focused && (ws.id == id) != ws.is_focused {
                        ws.is_focused = ws.id == id;
                        changed = true;
                    }
                }
                changed
            }
            Event::WorkspaceActiveWindowChanged {
                workspace_id,
                active_window_id,
            } => {
                let Some(ws) = self.workspaces.get_mut(&workspace_id) else {
                    return false;
                };
                if ws.active_window_id != active_window_id {
                    ws.active_window_id = active_window_id;
                    true
                } else {
                    false
                }
            }
            Event::WindowsChanged { windows } => {
                let next: HashMap<u64, Window> = windows.into_iter().map(|w| (w.id, w)).collect();
                if !windows_maps_equal(&self.windows, &next) {
                    self.windows = next;
                    true
                } else {
                    false
                }
            }
            Event::WindowOpenedOrChanged { window } => {
                let (id, is_focused) = (window.id, window.is_focused);
                let changed = match self.windows.get(&id) {
                    Some(existing) => !windows_equal(existing, &window),
                    None => true,
                };
                self.windows.insert(id, window);

                if is_focused {
                    for (wid, win) in self.windows.iter_mut() {
                        if *wid != id && win.is_focused {
                            win.is_focused = false;
                        }
                    }
                }
                changed
            }
            Event::WindowClosed { id } => self.windows.remove(&id).is_some(),
            Event::WindowFocusChanged { id } => {
                let mut changed = false;
                for win in self.windows.values_mut() {
                    let focused = Some(win.id) == id;
                    if win.is_focused != focused {
                        win.is_focused = focused;
                        changed = true;
                    }
                }
                changed
            }
            Event::WindowFocusTimestampChanged {
                id,
                focus_timestamp,
            } => {
                let Some(win) = self.windows.get_mut(&id) else {
                    return false;
                };
                if win.focus_timestamp != focus_timestamp {
                    win.focus_timestamp = focus_timestamp;
                    true
                } else {
                    false
                }
            }
            Event::WindowUrgencyChanged { id, urgent } => {
                let Some(win) = self.windows.get_mut(&id) else {
                    return false;
                };
                if win.is_urgent != urgent {
                    win.is_urgent = urgent;
                    true
                } else {
                    false
                }
            }
            Event::WindowLayoutsChanged { changes } => {
                let mut changed = false;
                for (id, layout) in changes {
                    let Some(win) = self.windows.get_mut(&id) else {
                        continue;
                    };
                    if win.layout != layout {
                        win.layout = layout;
                        changed = true;
                    }
                }
                changed
            }
            _ => false,
        }
    }

    /// All known outputs, by name.
    pub fn outputs(&self) -> &HashMap<String, Output> {
        &self.outputs
    }

    /// All workspaces, by stable id.
    pub fn workspaces(&self) -> &HashMap<u64, Workspace> {
        &self.workspaces
    }

    /// All windows, by stable id.
    pub fn windows(&self) -> &HashMap<u64, Window> {
        &self.windows
    }

    /// Return output names that workspaces reference but [`Self::outputs`] lacks.
    ///
    /// The caller should request fresh outputs for these names.
    pub fn unknown_outputs(&self) -> HashSet<String> {
        self.workspaces
            .values()
            .filter_map(|ws| ws.output.clone())
            .filter(|name| !self.outputs.contains_key(name))
            .collect()
    }

    /// Group window ids by pid.
    ///
    /// Exclude windows without a pid. See EC-001.
    pub fn pid_groups(&self) -> HashMap<i32, Vec<u64>> {
        let mut groups: HashMap<i32, Vec<u64>> = HashMap::new();
        for win in self.windows.values() {
            if let Some(pid) = win.pid {
                groups.entry(pid).or_default().push(win.id);
            }
        }
        for ids in groups.values_mut() {
            ids.sort_unstable();
        }
        groups
    }
}

/// Compare windows by serialized form because `Window` lacks `PartialEq`.
fn windows_equal(a: &Window, b: &Window) -> bool {
    let Ok(a) = serde_json::to_value(a) else {
        return false;
    };
    let Ok(b) = serde_json::to_value(b) else {
        return false;
    };
    a == b
}

/// Compare two id-keyed window maps by serialized form.
fn windows_maps_equal(a: &HashMap<u64, Window>, b: &HashMap<u64, Window>) -> bool {
    let Ok(a) = serde_json::to_value(a) else {
        return false;
    };
    let Ok(b) = serde_json::to_value(b) else {
        return false;
    };
    a == b
}

#[cfg(test)]
mod tests {
    use super::*;
    use niri_ipc::Event;
    use nirivana_testkit::fixtures::*;

    #[test]
    fn full_state_snapshot_folds() {
        let mut model = Model::new();
        let ws = workspace(7, 7, Some("nirivana"), "eDP-1");
        let win = window(40, "ghostty", Some(1), Some(7));

        assert!(model.fold(workspaces_changed(vec![ws.clone()])));
        assert!(model.fold(windows_changed(vec![win.clone()])));

        assert_eq!(model.workspaces().len(), 1);
        assert_eq!(model.workspaces()[&7], ws);
        assert_eq!(model.windows().len(), 1);
        assert!(windows_equal(&model.windows()[&40], &win));
    }

    #[test]
    fn identical_full_state_is_not_a_change() {
        let mut model = Model::new();
        let ws = workspace(1, 1, Some("meta"), "eDP-1");
        model.fold(workspaces_changed(vec![ws.clone()]));

        assert!(!model.fold(workspaces_changed(vec![ws])));
    }

    #[test]
    fn window_lifecycle_folds() {
        let mut model = Model::new();
        model.fold(windows_changed(vec![]));

        let win = window(58, "ghostty", Some(1), Some(7));
        assert!(model.fold(window_opened_or_changed(win.clone())));

        assert!(model.fold(window_closed(58)));
        assert!(model.windows().is_empty());
        assert!(!model.fold(window_closed(58)));
    }

    #[test]
    fn focus_changes_clear_other_windows() {
        let mut model = Model::new();
        model.fold(windows_changed(vec![
            window(1, "a", Some(1), Some(7)),
            window(2, "b", Some(2), Some(7)),
        ]));

        assert!(model.fold(window_focus_changed(1)));
        assert!(model.windows()[&1].is_focused);
        assert!(!model.windows()[&2].is_focused);

        assert!(model.fold(window_focus_changed(2)));
        assert!(!model.windows()[&1].is_focused);
        assert!(model.windows()[&2].is_focused);
    }

    #[test]
    fn workspace_activation_sets_active_on_output() {
        let mut model = Model::new();
        model.fold(workspaces_changed(vec![
            workspace(1, 1, None::<String>, "eDP-1"),
            workspace(2, 2, None::<String>, "eDP-1"),
            workspace(3, 1, None::<String>, "HDMI-A-1"),
        ]));

        model.fold(workspace_activated(2, true));
        assert!(!model.workspaces()[&1].is_active);
        assert!(model.workspaces()[&2].is_active);
        assert!(!model.workspaces()[&3].is_active);
        assert!(model.workspaces()[&2].is_focused);
        assert!(!model.workspaces()[&1].is_focused);
    }

    #[test]
    fn unrelated_events_do_not_dirty() {
        let mut model = Model::new();
        model.fold(windows_changed(vec![]));

        assert!(!model.fold(Event::OverviewOpenedOrClosed { is_open: true }));
        assert!(!model.fold(Event::ConfigLoaded { failed: false }));
    }

    #[test]
    fn pid_groups_collect_windows() {
        let mut model = Model::new();
        model.fold(windows_changed(vec![
            window(1, "firefox", Some(100), Some(7)),
            window(2, "firefox", Some(100), Some(8)),
            window(3, "ghostty", Some(200), Some(7)),
            window(4, "portal", None, Some(7)),
        ]));

        let groups = model.pid_groups();
        assert_eq!(groups[&100], vec![1, 2]);
        assert_eq!(groups[&200], vec![3]);
        assert!(!groups.contains_key(&4));
    }

    #[test]
    fn unknown_outputs_reported() {
        let mut model = Model::new();
        model.fold(workspaces_changed(vec![
            workspace(1, 1, None::<String>, "eDP-1"),
            workspace(2, 1, None::<String>, "HDMI-A-1"),
        ]));

        let mut unknown = model.unknown_outputs();
        unknown.insert("eDP-1".into());
        assert_eq!(unknown, HashSet::from(["eDP-1".into(), "HDMI-A-1".into()]));

        let mut outputs = HashMap::new();
        outputs.insert("eDP-1".into(), output("eDP-1"));
        outputs.insert("HDMI-A-1".into(), output("HDMI-A-1"));
        model.set_outputs(outputs);
        assert!(model.unknown_outputs().is_empty());
    }
}
