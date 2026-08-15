//! Launch command resolution.
//!
//! Groups captured windows by pid into application instances and infers each
//! instance's launch command from the real executable path via `/proc/<pid>/exe`
//! (FR-004). Windows without a pid are excluded (EC-001).

use std::path::PathBuf;

use nirivana_model::Model;

/// An application instance: the windows sharing one pid plus the inferred
/// launch command.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ApplicationInstance {
    /// The process id that owns this instance's windows.
    pub pid: i32,
    /// The resolved launch command (absolute executable path), if inferable.
    pub launch_command: Option<PathBuf>,
    /// Ids of the windows belonging to this instance, ascending.
    pub window_ids: Vec<u64>,
}

/// Resolves a pid to the real path of its executable.
pub trait ExecutableResolver {
    /// The absolute path of the executable backing `pid`, or `None` if it
    /// cannot be resolved (e.g. the process already exited).
    fn executable(&self, pid: i32) -> Option<PathBuf>;
}

/// Reads executable paths from a procfs-style tree (defaults to `/proc`).
pub struct ProcResolver {
    root: PathBuf,
}

impl ProcResolver {
    /// A resolver rooted at the real `/proc`.
    pub fn new() -> Self {
        Self {
            root: PathBuf::from("/proc"),
        }
    }

    /// A resolver rooted at `root` (for tests with a synthetic procfs tree).
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

impl Default for ProcResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl ExecutableResolver for ProcResolver {
    fn executable(&self, pid: i32) -> Option<PathBuf> {
        let exe = self.root.join(pid.to_string()).join("exe");
        std::fs::read_link(exe).ok()
    }
}

/// Group the model's windows by pid into application instances.
///
/// Windows without a pid are excluded. Instances are ordered by pid.
pub fn infer_instances<R: ExecutableResolver>(
    model: &Model,
    resolver: &R,
) -> Vec<ApplicationInstance> {
    let mut instances: Vec<ApplicationInstance> = Vec::new();
    for (pid, mut window_ids) in model.pid_groups() {
        window_ids.sort_unstable();
        instances.push(ApplicationInstance {
            pid,
            launch_command: resolver.executable(pid),
            window_ids,
        });
    }
    instances.sort_by_key(|i| i.pid);
    instances
}

#[cfg(test)]
mod tests {
    use super::*;
    use nirivana_model::Model;
    use nirivana_testkit::fixtures::*;
    use std::path::Path;

    fn model_with_windows(windows: Vec<niri_ipc::Window>) -> Model {
        let mut model = Model::new();
        model.fold(windows_changed(windows));
        model
    }

    fn resolver_for(paths: &[(i32, &str)]) -> ProcResolver {
        let root = std::env::temp_dir().join(format!(
            "nirivana-proc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for (pid, target) in paths {
            let pid_dir = root.join(pid.to_string());
            std::fs::create_dir_all(&pid_dir).unwrap();
            std::os::unix::fs::symlink(target, pid_dir.join("exe")).unwrap();
        }
        ProcResolver::with_root(&root)
    }

    #[test]
    fn groups_windows_by_pid_and_resolves_exe() {
        let model = model_with_windows(vec![
            window(1, "firefox", Some(100), Some(7)),
            window(2, "firefox", Some(100), Some(7)),
            window(3, "ghostty", Some(200), Some(7)),
        ]);

        let resolver = resolver_for(&[(100, "/usr/bin/firefox"), (200, "/usr/bin/ghostty")]);
        let instances = infer_instances(&model, &resolver);

        assert_eq!(instances.len(), 2);
        assert_eq!(instances[0].pid, 100);
        assert_eq!(
            instances[0].launch_command.as_deref(),
            Some(Path::new("/usr/bin/firefox"))
        );
        assert_eq!(instances[0].window_ids, vec![1, 2]);
        assert_eq!(instances[1].pid, 200);
        assert_eq!(instances[1].window_ids, vec![3]);
    }

    #[test]
    fn windows_without_pid_are_excluded() {
        let model = model_with_windows(vec![
            window(1, "firefox", Some(100), Some(7)),
            window(2, "portal", None, Some(7)),
        ]);

        let resolver = resolver_for(&[(100, "/usr/bin/firefox")]);
        let instances = infer_instances(&model, &resolver);

        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].pid, 100);
    }

    #[test]
    fn missing_proc_entry_yields_none() {
        let model = model_with_windows(vec![window(1, "ghostty", Some(200), Some(7))]);

        let resolver = resolver_for(&[]);
        let instances = infer_instances(&model, &resolver);

        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].launch_command, None);
    }

    #[test]
    fn proc_resolver_reads_procfs_symlink() {
        let root = std::env::temp_dir().join(format!(
            "nirivana-proc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let pid_dir = root.join("1234");
        std::fs::create_dir_all(&pid_dir).unwrap();
        std::fs::write(root.join("target-bin"), b"#!/bin/sh\n").unwrap();
        std::os::unix::fs::symlink(root.join("target-bin"), pid_dir.join("exe")).unwrap();

        let resolver = ProcResolver::with_root(&root);
        assert_eq!(
            resolver.executable(1234).as_deref(),
            Some(root.join("target-bin").as_path())
        );

        std::fs::remove_dir_all(&root).unwrap();
    }
}
