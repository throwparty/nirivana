//! Infer launch commands from captured windows.
//!
//! Group windows by pid into application instances and read each instance's
//! executable path from `/proc/<pid>/exe`. See FR-004. Exclude windows without
//! a pid. See EC-001. The restore crate applies configuration overrides and
//! restore policies from `nirivana-config`. It also checks whether each
//! executable still exists before spawning it. See EC-007.

use std::path::PathBuf;

use nirivana_model::Model;

/// Group the windows that share a pid and store the inferred launch command.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ApplicationInstance {
    /// Identify the process that owns this instance's windows.
    pub pid: i32,
    /// Store the absolute executable path when it can be inferred.
    pub launch_command: Option<PathBuf>,
    /// List the instance's window ids in ascending order.
    pub window_ids: Vec<u64>,
}

/// Resolve a pid to its executable path.
pub trait ExecutableResolver {
    /// Return the absolute executable path for `pid`. Return `None` when the
    /// path cannot be resolved, such as after the process exits.
    fn executable(&self, pid: i32) -> Option<PathBuf>;
}

/// Read executable paths from a procfs-style tree rooted at `/proc` by default.
pub struct ProcResolver {
    root: PathBuf,
}

impl ProcResolver {
    /// Resolve executables through the system `/proc` tree.
    pub fn new() -> Self {
        Self {
            root: PathBuf::from("/proc"),
        }
    }

    /// Resolve executables through `root`. Tests can supply a synthetic procfs
    /// tree.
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

/// Return whether `exe` exists. Resolve a bare name through `$PATH`.
///
/// An upgrade can remove inferred paths under `/nix/store` and other immutable
/// stores. Restore skips an application when its resolved executable is gone.
/// See EC-007.
pub fn executable_exists(exe: &str) -> bool {
    let path = std::path::Path::new(exe);
    if path.components().count() > 1 {
        return path.is_file();
    }
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(exe).is_file()))
        .unwrap_or(false)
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

    #[test]
    fn executable_exists_checks_filesystem_without_path() {
        let dir = std::env::temp_dir().join(format!(
            "nirivana-exists-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bin"), []).unwrap();
        std::os::unix::fs::symlink(dir.join("bin"), dir.join("link")).unwrap();

        assert!(executable_exists(dir.join("bin").to_str().unwrap()));
        assert!(executable_exists(dir.join("link").to_str().unwrap()));
        assert!(!executable_exists(dir.join("missing").to_str().unwrap()));
        assert!(!executable_exists("definitely-not-a-real-command"));

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
