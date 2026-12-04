//! Serialize session state in a versioned JSON document.
//!
//! The document contains `{version, outputs, workspaces, applications, windows}`.
//! See FR-001 and FR-003. Output names and per-output workspace indices key the
//! workspace records. Window ids key the window records, which workspaces and
//! applications reference. Atomic writes use a temporary file and rename. Load
//! accepts unknown fields for forward compatibility. See NFR-004.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use niri_ipc::{Output, Window};
use nirivana_launch::ApplicationInstance;
use nirivana_model::Model;
use serde::{Deserialize, Serialize};

/// Current snapshot schema version.
pub const SCHEMA_VERSION: u32 = 1;

/// Store a versioned session document.
///
/// This type does not implement `PartialEq` because `niri_ipc::Window` and
/// `niri_ipc::Output` do not implement equality. Compare JSON values instead.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotDocument {
    /// Schema version of this document.
    pub version: u32,
    /// Connected outputs, keyed by name.
    pub outputs: HashMap<String, Output>,
    /// Workspaces, keyed by output name then per-output workspace index.
    pub workspaces: HashMap<String, HashMap<u8, WorkspaceRecord>>,
    /// Application instances, stored separately.
    pub applications: Vec<ApplicationRecord>,
    /// Windows, keyed by window id.
    pub windows: HashMap<u64, Window>,
}

/// A workspace within its output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceRecord {
    /// Stable workspace id.
    pub id: u64,
    /// Optional workspace name.
    pub name: Option<String>,
    /// Ids of the windows on this workspace, ascending.
    pub window_ids: Vec<u64>,
}

/// An application instance record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplicationRecord {
    /// The app_id shared by the instance's windows, if any.
    pub app_id: Option<String>,
    /// The launch command, if inferable.
    pub launch_command: Option<String>,
    /// Ids of the windows belonging to this instance, ascending.
    pub window_ids: Vec<u64>,
}

/// Error type for snapshot load/write.
#[derive(Debug)]
pub enum Error {
    /// Underlying IO failure.
    Io(io::Error),
    /// Serialization or deserialization failure.
    Json(serde_json::Error),
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Json(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

/// Build a document from a model and its inferred application instances.
///
/// Exclude windows without a pid. See EC-001. Workspaces and applications
/// reference windows by id. Restore uses the output name and workspace index to
/// place windows instead of their previous live ids.
pub fn from_model(model: &Model, instances: &[ApplicationInstance]) -> SnapshotDocument {
    let windows: HashMap<u64, Window> = model
        .windows()
        .iter()
        .filter(|(_, w)| w.pid.is_some())
        .map(|(id, w)| (*id, w.clone()))
        .collect();

    let mut workspaces: HashMap<String, HashMap<u8, WorkspaceRecord>> = HashMap::new();
    for ws in model.workspaces().values() {
        let output = ws.output.clone().unwrap_or_default();
        let mut window_ids: Vec<u64> = windows
            .values()
            .filter(|w| w.workspace_id == Some(ws.id))
            .map(|w| w.id)
            .collect();
        window_ids.sort_unstable();
        workspaces.entry(output).or_default().insert(
            ws.idx,
            WorkspaceRecord {
                id: ws.id,
                name: ws.name.clone(),
                window_ids,
            },
        );
    }

    let applications = instances
        .iter()
        .map(|i| ApplicationRecord {
            app_id: first_app_id(model, &i.window_ids),
            launch_command: i
                .launch_command
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            window_ids: i.window_ids.clone(),
        })
        .collect();

    SnapshotDocument {
        version: SCHEMA_VERSION,
        outputs: model.outputs().clone(),
        workspaces,
        applications,
        windows,
    }
}

/// Return the first app_id among the given windows in ascending id order.
fn first_app_id(model: &Model, window_ids: &[u64]) -> Option<String> {
    window_ids
        .iter()
        .filter_map(|id| model.windows().get(id))
        .filter_map(|w| w.app_id.clone())
        .next()
}

/// Load a document, tolerating unknown fields for forward compatibility.
pub fn load(path: impl AsRef<Path>) -> Result<SnapshotDocument, Error> {
    let json = fs::read_to_string(path)?;
    Ok(serde_json::from_str(&json)?)
}

/// Write a document atomically with a temporary file and rename.
pub fn write_atomic(path: impl AsRef<Path>, doc: &SnapshotDocument) -> Result<(), Error> {
    let path = path.as_ref();
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session.json".to_string());
    let tmp = parent.join(format!(".{file_name}.tmp"));

    fs::create_dir_all(parent)?;
    let json = serde_json::to_string_pretty(doc)?;
    fs::write(&tmp, json)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// The default snapshot output path.
pub fn default_path() -> PathBuf {
    let dir = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").unwrap_or_default();
            PathBuf::from(home).join(".local/share")
        });
    dir.join("nirivana/session.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use nirivana_testkit::fixtures::*;

    fn model(workspaces: Vec<niri_ipc::Workspace>, windows: Vec<Window>) -> Model {
        let mut model = Model::new();
        model.fold(workspaces_changed(workspaces));
        model.fold(windows_changed(windows));
        let mut outputs = HashMap::new();
        outputs.insert("eDP-1".into(), output("eDP-1"));
        model.set_outputs(outputs);
        model
    }

    fn instances(model: &Model) -> Vec<ApplicationInstance> {
        nirivana_launch::infer_instances(
            model,
            &nirivana_launch::ProcResolver::with_root("/nonexistent"),
        )
    }

    #[test]
    fn document_matches_session_state() {
        let model = model(
            vec![workspace(7, 7, Some("nirivana"), "eDP-1")],
            vec![window(40, "ghostty", Some(4890), Some(7))],
        );

        let doc = from_model(&model, &instances(&model));

        assert_eq!(doc.version, SCHEMA_VERSION);
        assert_eq!(doc.outputs.len(), 1);
        assert_eq!(
            doc.workspaces["eDP-1"][&7].name.as_deref(),
            Some("nirivana")
        );
        assert_eq!(doc.workspaces["eDP-1"][&7].window_ids, vec![40]);
        assert_eq!(doc.applications.len(), 1);
        assert_eq!(doc.applications[0].window_ids, vec![40]);
        assert_eq!(doc.applications[0].launch_command, None);
        assert_eq!(doc.windows.len(), 1);
    }

    #[test]
    fn windows_without_pid_are_excluded() {
        let model = model(
            vec![workspace(7, 7, None::<String>, "eDP-1")],
            vec![
                window(40, "ghostty", Some(4890), Some(7)),
                window(41, "portal", None, Some(7)),
            ],
        );

        let doc = from_model(&model, &instances(&model));

        assert_eq!(doc.windows.len(), 1);
        assert!(!doc.windows.contains_key(&41));
        assert_eq!(doc.workspaces["eDP-1"][&7].window_ids, vec![40]);
    }

    #[test]
    fn serialization_round_trips() {
        let model = model(
            vec![workspace(7, 7, Some("nirivana"), "eDP-1")],
            vec![window(40, "ghostty", Some(4890), Some(7))],
        );
        let doc = from_model(&model, &instances(&model));

        let json = serde_json::to_string_pretty(&doc).unwrap();
        let loaded: SnapshotDocument = serde_json::from_str(&json).unwrap();
        assert_eq!(
            serde_json::to_value(loaded).unwrap(),
            serde_json::to_value(doc).unwrap()
        );
    }

    #[test]
    fn load_tolerates_unknown_fields() {
        let model = model(
            vec![workspace(7, 7, Some("nirivana"), "eDP-1")],
            vec![window(40, "ghostty", Some(4890), Some(7))],
        );
        let doc = from_model(&model, &instances(&model));
        let mut json = serde_json::to_string_pretty(&doc).unwrap();

        json = json.replace(
            "\"version\": 1",
            "\"version\": 1,\n  \"future_field\": {\"x\": 1}",
        );

        let loaded: SnapshotDocument = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.version, 1);
    }

    #[test]
    fn atomic_write_round_trips_and_cleans_tmp() {
        let model = model(
            vec![workspace(7, 7, Some("nirivana"), "eDP-1")],
            vec![window(40, "ghostty", Some(4890), Some(7))],
        );
        let doc = from_model(&model, &instances(&model));

        let dir = std::env::temp_dir().join(format!(
            "nirivana-snap-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");

        write_atomic(&path, &doc).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(
            serde_json::to_value(loaded).unwrap(),
            serde_json::to_value(doc).unwrap()
        );

        let entries: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            entries.iter().all(|f| f == "session.json"),
            "no temp files left: {entries:?}"
        );

        fs::remove_dir_all(&dir).unwrap();
    }
}
