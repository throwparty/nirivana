use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Args, Parser, Subcommand};
use nirivana_ipc::niri_ipc::{Action, Event, Output, Request, Response, WorkspaceReferenceArg};
use nirivana_ipc::{IpcClient, PollEvent, SocketClient};
use nirivana_model::Model;
use signal_hook::consts::{SIGINT, SIGTERM};

#[derive(Parser)]
#[command(name = "nirivana", about = "Niri session management")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Probe the live session and print state as JSON.
    Probe {
        #[command(subcommand)]
        target: ProbeTarget,
    },
    /// Dev check: folded model must equal a fresh request of windows, workspaces, outputs.
    Check,
    /// Print the applications that would be inferred from the live session.
    Infer,
    /// Capture the session to the versioned snapshot document.
    Snapshot {
        /// Output path (defaults to ~/.local/share/nirivana/session.json).
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Recreate a snapshot's session state in the current session.
    ///
    /// Reconstructs the recorded workspace layout, then spawns each recorded
    /// application once and distributes its windows to their recorded
    /// workspaces. Pre-existing and unmatched windows are left untouched.
    Restore {
        /// Snapshot input path (defaults to ~/.local/share/nirivana/session.json).
        #[arg(short, long)]
        input: Option<PathBuf>,
        /// Config file path (defaults to $XDG_CONFIG_HOME/nirivana/config.toml).
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Apply a named workspace preset from the config.
    Apply {
        /// Preset name from `[[presets]]`.
        preset: String,
        /// Variable substitution, as KEY=VALUE. Repeat for multiple variables.
        #[arg(long = "var", value_name = "KEY=VALUE")]
        vars: Vec<String>,
        /// Do not focus the preset workspace after applying it.
        #[arg(long)]
        no_focus: bool,
        /// Config file path (defaults to $XDG_CONFIG_HOME/nirivana/config.toml).
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Capture loop: fold the event stream and write the snapshot at most once
    /// per interval (default 300s, from config), only when the model changed.
    Daemon {
        /// Snapshot output path (defaults to ~/.local/share/nirivana/session.json).
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Config file path (defaults to $XDG_CONFIG_HOME/nirivana/config.toml).
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Destructive and experimental commands for the restore test cycle.
    Test {
        #[command(subcommand)]
        target: TestTarget,
    },
}

#[derive(Subcommand)]
enum ProbeTarget {
    /// Print open windows.
    Windows,
    /// Print workspaces.
    Workspaces,
    /// Print connected outputs.
    Outputs,
    /// Print the event stream as events arrive.
    Events,
}

#[derive(Subcommand)]
enum TestTarget {
    /// Close every open window.
    ///
    /// Destructive. Used by the restore test cycle; not for normal use.
    CloseWindows,
    /// Spawn one application and place its window.
    ///
    /// Used by the restore test cycle to verify a spawned window lands on a
    /// target workspace, sized as recorded, without stealing focus.
    Restore(RestoreArgs),
}

/// The snapshot write sink used by the daemon capture loop.
type FlushFn<'a> = dyn FnMut(&mut Model) -> Result<(), Box<dyn std::error::Error>> + 'a;

/// The daemon's event source: yields the next event, waiting at most `timeout`.
type EventSourceFn<'a> = dyn FnMut(Duration) -> Result<PollEvent, Box<dyn std::error::Error>> + 'a;

#[derive(Args)]
struct RestoreArgs {
    /// The app_id of the window to place.
    #[arg(long)]
    app_id: String,
    /// The target workspace index to move the window to.
    #[arg(long, default_value_t = 1)]
    workspace_index: u8,
    /// The recorded window width as a percentage of the working area.
    #[arg(long)]
    width_pct: Option<f64>,
    /// The recorded window height as a percentage of the working area.
    #[arg(long)]
    height_pct: Option<f64>,
    /// The command to spawn, as a single string (split on whitespace).
    #[arg(long, required = true)]
    command: String,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    match cli.command {
        Command::Probe { target } => probe(target),
        Command::Check => check(),
        Command::Infer => infer(),
        Command::Snapshot { output } => snapshot(output),
        Command::Restore { input, config } => restore(input, config),
        Command::Apply {
            preset,
            vars,
            no_focus,
            config,
        } => apply(preset, vars, no_focus, config),
        Command::Daemon { output, config } => daemon(output, config),
        Command::Test { target } => test(target),
    }
}

fn probe(target: ProbeTarget) -> Result<(), Box<dyn std::error::Error>> {
    let mut client = SocketClient::connect()?;
    let request = match target {
        ProbeTarget::Windows => Request::Windows,
        ProbeTarget::Workspaces => Request::Workspaces,
        ProbeTarget::Outputs => Request::Outputs,
        ProbeTarget::Events => {
            client.subscribe()?;
            while let Some(event) = client.next_event()? {
                println!("{}", serde_json::to_string(&event)?);
            }
            return Ok(());
        }
    };
    let response = client.request(request)?;
    let json = match response {
        Response::Windows(windows) => serde_json::to_string(&windows)?,
        Response::Workspaces(workspaces) => serde_json::to_string(&workspaces)?,
        Response::Outputs(outputs) => serde_json::to_string(&outputs)?,
        other => return Err(format!("unexpected response: {other:?}").into()),
    };
    println!("{json}");
    Ok(())
}

/// Assert that folding the event stream equals a fresh request of state.
///
/// Uses two connections: one stays in request mode for the fresh snapshot,
/// the other subscribes and folds the up-front full state.
fn check() -> Result<(), Box<dyn std::error::Error>> {
    let fresh_model = capture_model()?;
    let workspaces = fresh_model.workspaces().clone();
    let windows = fresh_model.windows().clone();
    let outputs = fresh_model.outputs().clone();

    let mut stream = SocketClient::connect()?;
    stream.subscribe()?;

    let mut model = Model::new();
    model.set_outputs(outputs);

    let mut saw_workspaces = false;
    let mut saw_windows = false;
    while !(saw_workspaces && saw_windows) {
        match stream.next_event()? {
            Some(event) => {
                let is_workspaces = matches!(&event, Event::WorkspacesChanged { .. });
                let is_windows = matches!(&event, Event::WindowsChanged { .. });
                let _ = model.fold(event);
                saw_workspaces |= is_workspaces;
                saw_windows |= is_windows;
            }
            None => return Err("event stream ended before full state arrived".into()),
        }
    }

    let mut failures = Vec::new();
    if model.workspaces() != &workspaces {
        failures.push("workspaces");
    }
    if json_value(&model.windows()) != json_value(&windows) {
        failures.push("windows");
    }

    if failures.is_empty() {
        println!("check: folded model matches fresh request (workspaces, windows); outputs seeded");
        Ok(())
    } else {
        Err(format!("check failed: mismatched {failures:?}").into())
    }
}

fn json_value<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

/// Print the application instances that would be inferred from the live session.
fn infer() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = SocketClient::connect()?;
    let windows = match client.request(Request::Windows)? {
        Response::Windows(windows) => windows,
        other => return Err(format!("unexpected response: {other:?}").into()),
    };

    let mut model = Model::new();
    model.fold(Event::WindowsChanged { windows });

    let resolver = nirivana_launch::ProcResolver::new();
    let instances = nirivana_launch::infer_instances(&model, &resolver);
    println!("{}", serde_json::to_string_pretty(&instances)?);
    Ok(())
}

/// Fetch the full session into a model via a fresh request of outputs, workspaces, windows.
fn capture_model() -> Result<Model, Box<dyn std::error::Error>> {
    let mut client = SocketClient::connect()?;
    let outputs = match client.request(Request::Outputs)? {
        Response::Outputs(outputs) => outputs,
        other => return Err(format!("unexpected response: {other:?}").into()),
    };
    let workspaces = match client.request(Request::Workspaces)? {
        Response::Workspaces(workspaces) => workspaces,
        other => return Err(format!("unexpected response: {other:?}").into()),
    };
    let windows = match client.request(Request::Windows)? {
        Response::Windows(windows) => windows,
        other => return Err(format!("unexpected response: {other:?}").into()),
    };

    let mut model = Model::new();
    model.set_outputs(outputs);
    model.fold(Event::WorkspacesChanged { workspaces });
    model.fold(Event::WindowsChanged { windows });
    Ok(model)
}

/// Capture the session to the versioned snapshot document.
fn snapshot(output: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    let model = capture_model()?;
    let resolver = nirivana_launch::ProcResolver::new();
    let instances = nirivana_launch::infer_instances(&model, &resolver);
    let doc = nirivana_snapshot::from_model(&model, &instances);

    let path = output.unwrap_or_else(nirivana_snapshot::default_path);
    nirivana_snapshot::write_atomic(&path, &doc)?;
    println!("snapshot written to {}", path.display());
    Ok(())
}

/// Recreate a snapshot's session state in the current session.
fn restore(
    input: Option<PathBuf>,
    config_path: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    let path = input.unwrap_or_else(nirivana_snapshot::default_path);
    let doc = nirivana_snapshot::load(&path)?;

    let config = nirivana_config::load(config_path.unwrap_or_else(nirivana_config::default_path))?;

    let mut actions = SocketClient::connect()?;
    let mut events = SocketClient::connect()?;
    let mut spawner = nirivana_restore::SystemSpawner;
    let tree = nirivana_restore::ProcTree::new();

    let report = nirivana_restore::restore(
        &mut actions,
        &mut events,
        &doc,
        &config,
        executable_exists,
        &mut spawner,
        &tree,
    )?;
    println!(
        "reconstructed {} workspace(s), handled {} application(s)",
        report.reconstructed_workspaces,
        report.launches.len()
    );
    if !report.unmapped_workspaces.is_empty() {
        println!(
            "  unmapped workspaces: {}",
            report.unmapped_workspaces.join(", ")
        );
    }

    for launch in &report.launches {
        print_launch_outcome(launch);
    }
    Ok(())
}

/// Print one launch outcome line.
fn print_launch_outcome(launch: &nirivana_restore::LaunchReport) {
    let app = launch.app_id.as_deref().unwrap_or("(no app_id)");
    match &launch.outcome {
        nirivana_restore::LaunchOutcome::Distributed(
            nirivana_restore::DistributeOutcome::Distributed { placed, total },
        ) => println!("  {app}: placed {placed}/{total} window(s)"),
        nirivana_restore::LaunchOutcome::Distributed(
            nirivana_restore::DistributeOutcome::StreamEnded { placed, total },
        ) => println!("  {app}: event stream ended after {placed}/{total} window(s)"),
        nirivana_restore::LaunchOutcome::Distributed(
            nirivana_restore::DistributeOutcome::TimedOut { placed, total },
        ) => println!("  {app}: timed out waiting for windows after {placed}/{total} window(s)"),
        nirivana_restore::LaunchOutcome::Launched => println!("  {app}: launched"),
        nirivana_restore::LaunchOutcome::Skipped { reason } => {
            println!("  {app}: skipped ({reason})")
        }
        nirivana_restore::LaunchOutcome::Failed { reason } => {
            println!("  {app}: failed ({reason})")
        }
    }
}

/// Apply a named workspace preset.
fn apply(
    preset_name: String,
    raw_vars: Vec<String>,
    no_focus: bool,
    config_path: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut vars = HashMap::new();
    for entry in raw_vars {
        let Some((key, value)) = entry.split_once('=') else {
            return Err(format!("--var expects KEY=VALUE, got {entry:?}").into());
        };
        if key.is_empty() {
            return Err(format!("--var has an empty key: {entry:?}").into());
        }
        vars.insert(key.to_string(), value.to_string());
    }

    let config = nirivana_config::load(config_path.unwrap_or_else(nirivana_config::default_path))?;
    let mut actions = SocketClient::connect()?;
    let mut events = SocketClient::connect()?;
    let mut spawner = nirivana_restore::SystemSpawner;
    let tree = nirivana_restore::ProcTree::new();

    let report = nirivana_restore::apply_preset(
        &mut actions,
        &mut events,
        &config,
        &preset_name,
        &vars,
        !no_focus,
        &mut spawner,
        &tree,
        &executable_exists,
    )?;

    println!(
        "applied preset {} to workspace {}",
        report.preset, report.workspace
    );
    for launch in &report.launches {
        print_launch_outcome(launch);
    }
    Ok(())
}

/// Whether a command's executable still exists (EC-007).
fn executable_exists(exe: &str) -> bool {
    nirivana_launch::executable_exists(exe)
}

/// Run the capture loop until the event stream ends.
///
/// Outputs are seeded once at connect and re-fetched on demand when a workspace
/// references an output the model does not yet know. The loop folds every event
/// into the model and, at most once per `config.snapshot_interval_secs`, writes
/// a snapshot only when the model changed since the previous write (FR-003).
fn daemon(
    output: Option<PathBuf>,
    config_path: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    let config = nirivana_config::load(config_path.unwrap_or_else(nirivana_config::default_path))?;
    let interval = Duration::from_secs(config.snapshot_interval_secs);
    let path = output.unwrap_or_else(nirivana_snapshot::default_path);

    let mut events = SocketClient::connect()?;
    events.subscribe()?;
    let mut outputs = SocketClient::connect()?;
    let initial_outputs = fetch_outputs(&mut outputs)?;

    let stop = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(SIGTERM, Arc::clone(&stop))?;
    signal_hook::flag::register(SIGINT, Arc::clone(&stop))?;
    let should_stop = move || stop.load(Ordering::Relaxed);

    let writes = run_capture_loop(
        initial_outputs,
        interval,
        Duration::from_secs(1),
        &Instant::now,
        &should_stop,
        &mut |timeout| events.poll_event(timeout).map_err(Into::into),
        &mut |model| flush_snapshot(&mut outputs, model, &path),
    )?;
    println!("daemon: stopped after {writes} snapshot write(s)");
    Ok(())
}

/// The daemon's core loop, parameterized over time, events, and the write sink
/// so the write cadence is unit-testable against a scripted event source.
///
/// Events fold into the model; when one changed it, a dirty flag is set. The
/// loop wakes at least every `tick` so a shutdown signal is noticed promptly,
/// and writes the snapshot at most once per interval when the model is dirty.
/// `Eof` and `stop` both flush any pending change before returning.
#[allow(clippy::too_many_arguments)]
fn run_capture_loop(
    initial_outputs: HashMap<String, Output>,
    interval: Duration,
    tick: Duration,
    now: &dyn Fn() -> Instant,
    stop: &dyn Fn() -> bool,
    next_event: &mut EventSourceFn<'_>,
    flush: &mut FlushFn<'_>,
) -> Result<usize, Box<dyn std::error::Error>> {
    let mut model = Model::new();
    model.set_outputs(initial_outputs);
    let mut dirty = false;
    let mut last_flush = now();
    let mut writes = 0;

    loop {
        if stop() {
            if std::mem::take(&mut dirty) {
                flush(&mut model)?;
                writes += 1;
            }
            return Ok(writes);
        }

        let remaining = interval.saturating_sub(now().duration_since(last_flush));
        let wait = remaining.min(tick);
        let at_boundary = wait == remaining;
        match next_event(wait)? {
            PollEvent::Event(event) => {
                if model.fold(event) {
                    dirty = true;
                }
            }
            PollEvent::TimedOut => {
                if at_boundary {
                    if std::mem::take(&mut dirty) {
                        flush(&mut model)?;
                        writes += 1;
                    }
                    last_flush = now();
                }
            }
            PollEvent::Eof => {
                if std::mem::take(&mut dirty) {
                    flush(&mut model)?;
                    writes += 1;
                }
                return Ok(writes);
            }
        }
    }
}

/// Fetch the connected outputs (request-mode client; a subscribed connection
/// can no longer issue requests).
fn fetch_outputs(
    client: &mut impl IpcClient,
) -> Result<HashMap<String, Output>, Box<dyn std::error::Error>> {
    match client.request(Request::Outputs)? {
        Response::Outputs(outputs) => Ok(outputs),
        other => Err(format!("unexpected response to Outputs: {other:?}").into()),
    }
}

/// Serialize the model to a snapshot document and write it atomically.
///
/// Workspaces often reference outputs that were connected before the daemon
/// started; re-fetch outputs on demand so the document is complete.
fn flush_snapshot(
    outputs: &mut impl IpcClient,
    model: &mut Model,
    path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    if !model.unknown_outputs().is_empty() {
        model.set_outputs(fetch_outputs(outputs)?);
    }
    let resolver = nirivana_launch::ProcResolver::new();
    let instances = nirivana_launch::infer_instances(model, &resolver);
    let doc = nirivana_snapshot::from_model(model, &instances);
    nirivana_snapshot::write_atomic(path, &doc)?;
    Ok(())
}

/// Close every open window.
fn close_windows() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = SocketClient::connect()?;
    let count = close_windows_with(&mut client)?;
    println!("closed {count} windows");
    Ok(())
}

/// Run a `test` subcommand.
fn test(target: TestTarget) -> Result<(), Box<dyn std::error::Error>> {
    match target {
        TestTarget::CloseWindows => close_windows(),
        TestTarget::Restore(args) => restore_one(args),
    }
}

/// Spawn one application and place its window on the target workspace.
fn restore_one(args: RestoreArgs) -> Result<(), Box<dyn std::error::Error>> {
    let command: Vec<String> = args.command.split_whitespace().map(String::from).collect();
    if command.is_empty() {
        return Err("empty command".into());
    }

    let mut actions = SocketClient::connect()?;
    let mut events = SocketClient::connect()?;
    events.subscribe()?;
    let mut spawner = nirivana_restore::SystemSpawner;
    let tree = nirivana_restore::ProcTree::new();
    let mut seen = HashSet::new();

    let launch = nirivana_restore::Launch {
        app_id: Some(args.app_id),
        command,
        cwd: None,
        env: HashMap::new(),
        placements: vec![nirivana_restore::Placement {
            workspace: WorkspaceReferenceArg::Index(args.workspace_index),
            size: match (args.width_pct, args.height_pct) {
                (Some(w), Some(h)) => Some((w / 100.0, h / 100.0)),
                _ => None,
            },
        }],
    };

    match nirivana_restore::spawn_and_distribute(
        &mut actions,
        &mut events,
        &launch,
        std::time::Duration::from_secs(30),
        &mut spawner,
        &tree,
        &mut seen,
    )? {
        nirivana_restore::DistributeOutcome::Distributed { placed, .. } => {
            println!(
                "placed {placed} window(s) on workspace {}",
                args.workspace_index
            );
            Ok(())
        }
        nirivana_restore::DistributeOutcome::StreamEnded { placed, total } => Err(format!(
            "event stream ended before all {total} placements were filled ({placed} placed)"
        )
        .into()),
        nirivana_restore::DistributeOutcome::TimedOut { placed, total } => Err(format!(
            "timed out waiting for windows after {placed}/{total} placements were filled"
        )
        .into()),
    }
}

/// Close every open window through the given client.
fn close_windows_with(client: &mut impl IpcClient) -> Result<usize, Box<dyn std::error::Error>> {
    let windows = match client.request(Request::Windows)? {
        Response::Windows(windows) => windows,
        other => return Err(format!("unexpected response: {other:?}").into()),
    };
    let count = windows.len();
    for window in windows {
        match client.request(Request::Action(Action::CloseWindow {
            id: Some(window.id),
        }))? {
            Response::Handled => {}
            other => return Err(format!("unexpected response: {other:?}").into()),
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nirivana_ipc::niri_ipc::Request;
    use nirivana_testkit::fixtures::{
        output, window, window_opened_or_changed, workspaces_changed,
    };
    use nirivana_testkit::mock::MockIpc;

    /// A scripted event source that returns each step in order and then `Eof`.
    fn scripted(
        steps: Vec<PollEvent>,
    ) -> impl FnMut(Duration) -> Result<PollEvent, Box<dyn std::error::Error>> {
        let mut iter = steps.into_iter();
        move |_timeout| Ok(iter.next().unwrap_or(PollEvent::Eof))
    }

    #[test]
    fn cadence_writes_nothing_while_static() {
        let writes = run_capture_loop(
            HashMap::new(),
            Duration::from_secs(60),
            Duration::from_secs(60),
            &Instant::now,
            &|| false,
            &mut scripted(vec![
                PollEvent::TimedOut,
                PollEvent::TimedOut,
                PollEvent::TimedOut,
                PollEvent::Eof,
            ]),
            &mut |_model| {
                panic!("no flush expected while the session is static");
                #[allow(unreachable_code)]
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(writes, 0);
    }

    #[test]
    fn cadence_flushes_once_per_interval_after_change() {
        let mut written = 0;
        let writes = run_capture_loop(
            HashMap::new(),
            Duration::from_secs(60),
            Duration::from_secs(60),
            &Instant::now,
            &|| false,
            &mut scripted(vec![
                PollEvent::Event(window_opened_or_changed(window(
                    1,
                    "ghostty",
                    Some(10),
                    Some(1),
                ))),
                PollEvent::TimedOut,
                PollEvent::TimedOut,
                PollEvent::Event(window_opened_or_changed(window(
                    2,
                    "zed",
                    Some(11),
                    Some(1),
                ))),
                PollEvent::TimedOut,
                PollEvent::Eof,
            ]),
            &mut |model: &mut Model| {
                written += 1;
                // Each flush sees every window folded so far.
                assert_eq!(model.windows().len(), written);
                Ok(())
            },
        )
        .unwrap();

        // One write per interval despite the intervening idle boundary, and a
        // burst inside one interval still yields at most one write.
        assert_eq!(writes, 2);
        assert_eq!(written, 2);
    }

    #[test]
    fn cadence_flushes_a_pending_change_on_eof() {
        let mut written = 0;
        let writes = run_capture_loop(
            HashMap::new(),
            Duration::from_secs(60),
            Duration::from_secs(60),
            &Instant::now,
            &|| false,
            &mut scripted(vec![
                PollEvent::Event(window_opened_or_changed(window(
                    1,
                    "ghostty",
                    Some(10),
                    Some(1),
                ))),
                PollEvent::Eof,
            ]),
            &mut |_model| {
                written += 1;
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(writes, 1);
        assert_eq!(written, 1, "the pending change is written before exit");
    }

    #[test]
    fn stop_signal_flushes_a_pending_change() {
        let stopped = std::cell::Cell::new(false);
        let mut written = 0;
        let writes = run_capture_loop(
            HashMap::new(),
            Duration::from_secs(60),
            Duration::from_secs(1),
            &Instant::now,
            &|| stopped.get(),
            &mut |_timeout| {
                stopped.set(true);
                Ok(PollEvent::Event(window_opened_or_changed(window(
                    1,
                    "ghostty",
                    Some(10),
                    Some(1),
                ))))
            },
            &mut |_model| {
                written += 1;
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(writes, 1);
        assert_eq!(written, 1, "the pending change is written before exit");
    }

    #[test]
    fn stop_signal_without_changes_writes_nothing() {
        let writes = run_capture_loop(
            HashMap::new(),
            Duration::from_secs(60),
            Duration::from_secs(1),
            &Instant::now,
            &|| true,
            &mut |_timeout| panic!("no event should be polled after a stop"),
            &mut |_model| panic!("no flush expected without a change"),
        )
        .unwrap();

        assert_eq!(writes, 0);
    }

    #[test]
    fn cadence_burst_in_one_interval_writes_once() {
        let writes = run_capture_loop(
            HashMap::new(),
            Duration::from_secs(60),
            Duration::from_secs(60),
            &Instant::now,
            &|| false,
            &mut scripted(vec![
                PollEvent::Event(window_opened_or_changed(window(
                    1,
                    "ghostty",
                    Some(10),
                    Some(1),
                ))),
                PollEvent::Event(window_opened_or_changed(window(
                    2,
                    "zed",
                    Some(11),
                    Some(1),
                ))),
                PollEvent::TimedOut,
                PollEvent::Eof,
            ]),
            &mut |_model| Ok(()),
        )
        .unwrap();

        assert_eq!(writes, 1);
    }

    #[test]
    fn daemon_loop_serves_events_from_the_mock_and_ends_on_eof() {
        let mut stream = MockIpc::new();
        stream.event(window_opened_or_changed(window(
            40,
            "ghostty",
            Some(10),
            Some(1),
        )));
        // Draining the scripted events then reports TimedOut (silent stream),
        // then the driver cap ends the loop with Eof.
        stream.subscribe().unwrap();
        stream.stays_open();
        let polls = std::cell::Cell::new(0);

        let mut next_event = move |timeout: Duration| {
            polls.set(polls.get() + 1);
            if polls.get() > 4 {
                Ok(PollEvent::Eof)
            } else {
                stream.poll_event(timeout).map_err(Into::into)
            }
        };

        let writes = run_capture_loop(
            HashMap::new(),
            Duration::from_secs(60),
            Duration::from_secs(60),
            &Instant::now,
            &|| false,
            &mut next_event,
            &mut |_model| Ok(()),
        )
        .unwrap();

        assert_eq!(writes, 1, "one change, one write; idles do not re-write");
    }

    #[test]
    fn flush_snapshot_refetches_unknown_outputs_and_writes_document() {
        let mut outputs = MockIpc::new();
        use std::collections::HashMap as Map;
        outputs.reply(Response::Outputs(Map::from([(
            "eDP-1".into(),
            output("eDP-1"),
        )])));

        let mut model = Model::new();
        model.fold(workspaces_changed(vec![
            nirivana_ipc::niri_ipc::Workspace {
                id: 7,
                idx: 7,
                name: Some("nirivana".into()),
                output: Some("eDP-1".into()),
                is_urgent: false,
                is_active: false,
                is_focused: false,
                active_window_id: None,
            },
        ]));
        model.fold(nirivana_ipc::niri_ipc::Event::WindowsChanged {
            windows: vec![window(40, "ghostty", Some(4890), Some(7))],
        });

        let dir = std::env::temp_dir().join(format!(
            "nirivana-daemon-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");

        flush_snapshot(&mut outputs, &mut model, &path).unwrap();

        let doc = nirivana_snapshot::load(&path).unwrap();
        assert_eq!(doc.version, nirivana_snapshot::SCHEMA_VERSION);
        assert!(doc.windows.contains_key(&40));
        assert_eq!(doc.workspaces["eDP-1"][&7].window_ids, vec![40]);
        assert_eq!(
            doc.applications[0].app_id.as_deref(),
            Some("ghostty"),
            "inferred from the window's app_id"
        );
        // The unknown output was fetched and seeded into the model.
        assert!(model.outputs().contains_key("eDP-1"));
        assert!(outputs
            .requests()
            .iter()
            .any(|r| matches!(r, Request::Outputs)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn close_windows_requests_windows_and_closes_each() {
        let mut mock = MockIpc::new();
        mock.reply(Response::Windows(vec![
            window(1, "ghostty", Some(10), Some(1)),
            window(2, "zed", Some(11), Some(1)),
            window(3, "firefox", Some(12), Some(2)),
        ]));

        let count = close_windows_with(&mut mock).unwrap();

        assert_eq!(count, 3);
        let requests = mock.requests();
        assert!(matches!(requests[0], Request::Windows));
        assert!(matches!(
            requests[1],
            Request::Action(Action::CloseWindow { id: Some(1) })
        ));
        assert!(matches!(
            requests[2],
            Request::Action(Action::CloseWindow { id: Some(2) })
        ));
        assert!(matches!(
            requests[3],
            Request::Action(Action::CloseWindow { id: Some(3) })
        ));
        assert_eq!(requests.len(), 4);
    }

    #[test]
    fn close_windows_with_no_windows_issues_only_windows_request() {
        let mut mock = MockIpc::new();
        mock.reply(Response::Windows(vec![]));

        let count = close_windows_with(&mut mock).unwrap();

        assert_eq!(count, 0);
        assert_eq!(mock.requests().len(), 1);
        assert!(matches!(mock.requests()[0], Request::Windows));
    }
}
