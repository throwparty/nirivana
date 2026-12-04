//! Launch processes and correlate them with windows.
//!
//! Restore spawns commands directly instead of asking Niri to spawn them. This
//! records which process and window belong to each launch. Match windows by the
//! child pid or a descendant pid, then by the inherited `NIRIVANA_LAUNCH_ID`
//! environment marker, and finally by app_id.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::Error;

/// A launched process and the identity used to match its windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchId {
    /// The direct child pid returned by the spawner.
    pub pid: u32,
    /// Marker placed in the child's environment.
    pub marker: String,
}

/// The command and environment for one launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnSpec {
    /// Command and argv.
    pub command: Vec<String>,
    /// Working directory, if one was configured.
    pub cwd: Option<PathBuf>,
    /// Extra environment variables.
    pub env: HashMap<String, String>,
}

/// Spawns a command for restore or preset application.
pub trait Spawner {
    /// Start `spec` and return the identity used to match its windows.
    fn spawn(&mut self, spec: &SpawnSpec) -> Result<LaunchId, Error>;
}

/// Spawn processes with `std::process::Command`.
#[derive(Debug, Default)]
pub struct SystemSpawner;

static LAUNCH_COUNTER: AtomicU64 = AtomicU64::new(1);

impl Spawner for SystemSpawner {
    fn spawn(&mut self, spec: &SpawnSpec) -> Result<LaunchId, Error> {
        let Some(program) = spec.command.first() else {
            return Err(Error::Launch("empty launch command".into()));
        };

        let marker = format!(
            "nirivana-{}-{}",
            std::process::id(),
            LAUNCH_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let mut command = Command::new(program);
        command.args(&spec.command[1..]);
        command.env("NIRIVANA_LAUNCH_ID", &marker);
        if let Some(cwd) = &spec.cwd {
            command.current_dir(cwd);
        }
        for (key, value) in &spec.env {
            command.env(key, value);
        }
        command.stdin(Stdio::null());

        let child = command.spawn().map_err(|e| {
            Error::Launch(format!("could not launch {}: {e}", spec.command.join(" ")))
        })?;
        let pid = child.id();
        // Reap the child when it exits so the daemon does not accumulate a
        // zombie for each application launched during the session.
        std::thread::spawn(move || {
            let mut child = child;
            let _ = child.wait();
        });
        Ok(LaunchId { pid, marker })
    }
}

/// Whether a window belongs to a launched process.
pub trait ProcessTree {
    /// Whether `pid` is the launched process, one of its descendants, or a
    /// process carrying its launch marker.
    fn matches(&self, launch: &LaunchId, pid: i32) -> bool;
}

/// Reads `/proc` to correlate windows with launches.
#[derive(Debug, Clone)]
pub struct ProcTree {
    root: PathBuf,
}

impl ProcTree {
    /// Read process relationships from the system `/proc` tree.
    pub fn new() -> Self {
        Self {
            root: PathBuf::from("/proc"),
        }
    }

    /// Read process relationships from `root`. Tests can supply a synthetic
    /// procfs tree.
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Direct and indirect children of `root`.
    fn descendants(&self, root: u32) -> HashSet<u32> {
        let mut seen = HashSet::new();
        let mut queue = vec![root];

        while let Some(pid) = queue.pop() {
            if !seen.insert(pid) {
                continue;
            }
            let task_dir = self.root.join(pid.to_string()).join("task");
            let Ok(tasks) = std::fs::read_dir(task_dir) else {
                continue;
            };
            for task in tasks.flatten() {
                let Ok(children) = std::fs::read_to_string(task.path().join("children")) else {
                    continue;
                };
                for child in children.split_whitespace() {
                    if let Ok(child) = child.parse::<u32>() {
                        if !seen.contains(&child) {
                            queue.push(child);
                        }
                    }
                }
            }
        }

        seen
    }

    /// Whether `pid` inherited the launch marker.
    fn has_marker(&self, pid: u32, marker: &str) -> bool {
        let Ok(environ) = std::fs::read(self.root.join(pid.to_string()).join("environ")) else {
            return false;
        };
        let needle = format!("NIRIVANA_LAUNCH_ID={marker}");
        environ
            .split(|byte| *byte == 0)
            .any(|entry| entry == needle.as_bytes())
    }
}

impl Default for ProcTree {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessTree for ProcTree {
    fn matches(&self, launch: &LaunchId, pid: i32) -> bool {
        if pid <= 0 {
            return false;
        }
        let pid = pid as u32;
        if pid == launch.pid || self.has_marker(pid, &launch.marker) {
            return true;
        }
        self.descendants(launch.pid).contains(&pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn tmp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "nirivana-proc-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn write_children(root: &Path, pid: u32, children: &str) {
        let task = root
            .join(pid.to_string())
            .join("task")
            .join(pid.to_string());
        std::fs::create_dir_all(&task).unwrap();
        std::fs::write(task.join("children"), children).unwrap();
    }

    #[test]
    fn matches_direct_and_indirect_children() {
        let root = tmp_root("descendants");
        write_children(&root, 100, "200 201");
        write_children(&root, 200, "300");
        write_children(&root, 201, "");
        write_children(&root, 300, "");
        let tree = ProcTree::with_root(&root);
        let launch = LaunchId {
            pid: 100,
            marker: "test".into(),
        };

        assert!(tree.matches(&launch, 100));
        assert!(tree.matches(&launch, 200));
        assert!(tree.matches(&launch, 300));
        assert!(!tree.matches(&launch, 400));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn matches_reparented_process_by_environment_marker() {
        let root = tmp_root("marker");
        let dir = root.join("400");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("environ"),
            b"PATH=/bin\0NIRIVANA_LAUNCH_ID=test\0HOME=/home/user\0",
        )
        .unwrap();
        let tree = ProcTree::with_root(&root);
        let launch = LaunchId {
            pid: 100,
            marker: "test".into(),
        };

        assert!(tree.matches(&launch, 400));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn empty_command_is_an_error() {
        let err = SystemSpawner
            .spawn(&SpawnSpec {
                command: Vec::new(),
                cwd: None,
                env: HashMap::new(),
            })
            .unwrap_err();
        assert!(matches!(err, Error::Launch(_)));
    }
}
