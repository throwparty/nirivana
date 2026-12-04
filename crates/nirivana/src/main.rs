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
#[command(name = "nirivana", about = "Save and restore Niri sessions")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Read live session state and print it as JSON.
    Probe {
        #[command(subcommand)]
        target: ProbeTarget,
    },
    /// Compare the folded model with fresh window and workspace requests.
    Check,
    /// Print the application instances inferred from the live session.
    Infer,
    /// Capture the session in a versioned snapshot document.
    Snapshot {
        /// Write the snapshot to this path. The default is ~/.local/share/nirivana/session.json.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Restore session state from a snapshot.
    ///
    /// Reconstruct the recorded workspace layout, launch each application
    /// according to its policy, and place its windows on their recorded
    /// workspaces. Leave pre-existing and unmatched windows untouched.
    Restore {
        /// Read the snapshot from this path. The default is ~/.local/share/nirivana/session.json.
        #[arg(short, long)]
        input: Option<PathBuf>,
        /// Read configuration from this path. The default is $XDG_CONFIG_HOME/nirivana/config.toml.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Open a named workspace preset from the configuration.
    Apply {
        /// Select a preset by name.
        preset: String,
        /// Set a variable as KEY=VALUE. Repeat this option to set multiple variables.
        #[arg(long = "var", value_name = "KEY=VALUE")]
        vars: Vec<String>,
        /// Do not focus the preset workspace after applying it.
        #[arg(long)]
        no_focus: bool,
        /// Read configuration from this path. The default is $XDG_CONFIG_HOME/nirivana/config.toml.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Capture session changes and write snapshots.
    ///
    /// Fold the Niri event stream into the session model. Write a changed model
    /// at most once per configured interval. The default interval is 300 seconds.
    Daemon {
        /// Write snapshots to this path. The default is ~/.local/share/nirivana/session.json.
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Read configuration from this path. The default is $XDG_CONFIG_HOME/nirivana/config.toml.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Run destructive and experimental restore test commands.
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
    /// Print each Niri event as it arrives.
    Events,
}

#[derive(Subcommand)]
enum TestTarget {
    /// Close every open window for the restore test cycle.
    ///
    /// This command is destructive. Do not use it during a normal session.
    CloseWindows,
    /// Launch one application and place its window.
    ///
    /// Verify that the window reaches the target workspace at the requested
    /// size without changing focus.
    Restore(RestoreArgs),
}

/// Write snapshots for the daemon capture loop.
type FlushFn<'a> = dyn FnMut(&mut Model) -> Result<(), Box<dyn std::error::Error>> + 'a;

/// Wait at most `timeout` for each event from the daemon event source.
type EventSourceFn<'a> = dyn FnMut(Duration) -> Result<PollEvent, Box<dyn std::error::Error>> + 'a;

#[derive(Args)]
struct RestoreArgs {
    /// Set the app_id of the window to place.
    #[arg(long)]
    app_id: String,
    /// Set the target workspace index.
    #[arg(long, default_value_t = 1)]
    workspace_index: u8,
    /// Set the recorded window width as a percentage of the working area.
    #[arg(long)]
    width_pct: Option<f64>,
    /// Set the recorded window height as a percentage of the working area.
    #[arg(long)]
    height_pct: Option<f64>,
    /// Command to spawn as one string. Nirivana splits the string on whitespace.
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

/// Check that the folded model matches fresh window and workspace state.
///
/// One connection requests the current state. A second connection subscribes
/// to the event stream and folds the initial full state.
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
        println!("check: folded model matches fresh workspace and window state");
        Ok(())
    } else {
        Err(format!("check failed: mismatched {failures:?}").into())
    }
}

fn json_value<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

/// Print the application instances inferred from the live session.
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

/// Request outputs, workspaces, and windows, then store them in a model.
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

/// Capture the session in a versioned snapshot document.
fn snapshot(output: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    let model = capture_model()?;
    let resolver = nirivana_launch::ProcResolver::new();
    let instances = nirivana_launch::infer_instances(&model, &resolver);
    let doc = nirivana_snapshot::from_model(&model, &instances);

    let path = output.unwrap_or_else(nirivana_snapshot::default_path);
    nirivana_snapshot::write_atomic(&path, &doc)?;
    println!("wrote snapshot to {}", path.display());
    Ok(())
}

/// Restore session state from a snapshot.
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
        "workspace reconstruction actions: {}",
        report.reconstructed_workspaces
    );
    println!("application outcomes: {}", report.launches.len());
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

/// Print the outcome of one application launch.
fn print_launch_outcome(launch: &nirivana_restore::LaunchReport) {
    let line = launch_outcome_line(launch);
    println!("{line}");
}

/// Format the outcome of one application launch.
fn launch_outcome_line(launch: &nirivana_restore::LaunchReport) -> String {
    let app = launch.app_id.as_deref().unwrap_or("no app_id");
    match &launch.outcome {
        nirivana_restore::LaunchOutcome::Distributed(
            nirivana_restore::DistributeOutcome::Distributed { placed, total },
        ) => format!("  {app}: window placements {placed}/{total}"),
        nirivana_restore::LaunchOutcome::Distributed(
            nirivana_restore::DistributeOutcome::StreamEnded { placed, total },
        ) => format!("  {app}: event stream ended with window placements {placed}/{total}"),
        nirivana_restore::LaunchOutcome::Distributed(
            nirivana_restore::DistributeOutcome::TimedOut { placed, total },
        ) => format!("  {app}: window placement timed out at {placed}/{total}"),
        nirivana_restore::LaunchOutcome::Launched => format!("  {app}: launched"),
        nirivana_restore::LaunchOutcome::Skipped { reason } => {
            format!("  {app}: skipped: {reason}")
        }
        nirivana_restore::LaunchOutcome::Failed { reason } => {
            format!("  {app}: failed: {reason}")
        }
    }
}

/// Open a named workspace preset.
fn apply(
    preset_name: String,
    raw_vars: Vec<String>,
    no_focus: bool,
    config_path: Option<PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut vars = HashMap::new();
    for entry in raw_vars {
        let Some((key, value)) = entry.split_once('=') else {
            return Err(format!("--var requires KEY=VALUE. Received {entry:?}.").into());
        };
        if key.is_empty() {
            return Err(format!("--var requires a non-empty key. Received {entry:?}.").into());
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

/// Return whether the command's executable still exists. See EC-007.
fn executable_exists(exe: &str) -> bool {
    nirivana_launch::executable_exists(exe)
}

/// Run the capture loop until the event stream ends or a signal requests stop.
///
/// Seed outputs when the daemon connects and fetch them again when a workspace
/// references an unknown output. Fold every event into the model. Write a
/// changed model at most once per `config.snapshot_interval_secs`. See FR-003.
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
    println!("daemon: stopped; snapshot writes {writes}");
    Ok(())
}

/// Run the daemon loop with injected time, event, and write functions so tests
/// can script the write cadence.
///
/// Set the dirty flag when an event changes the model. Wake at least every
/// `tick` to observe shutdown signals. Write a dirty model at most once per
/// interval. Both `Eof` and `stop` flush a pending change before returning.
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

/// Fetch connected outputs through a request-mode client.
///
/// Subscribed connections cannot issue requests.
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
/// Fetch outputs on demand because workspaces can reference outputs that were
/// connected before the daemon started.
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
    println!("closed windows: {count}");
    Ok(())
}

/// Run the selected `test` subcommand.
fn test(target: TestTarget) -> Result<(), Box<dyn std::error::Error>> {
    match target {
        TestTarget::CloseWindows => close_windows(),
        TestTarget::Restore(args) => restore_one(args),
    }
}

/// Launch one application and place its window on the target workspace.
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
                "placed windows on workspace {}: {placed}",
                args.workspace_index
            );
            Ok(())
        }
        nirivana_restore::DistributeOutcome::StreamEnded { placed, total } => {
            Err(format!("event stream ended with {placed} of {total} windows placed").into())
        }
        nirivana_restore::DistributeOutcome::TimedOut { placed, total } => Err(format!(
            "window placement timed out with {placed} of {total} windows placed"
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
    use clap::CommandFactory;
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

        // An idle interval does not cause another write. A burst within one
        // interval produces only one write.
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
        // After the scripted events drain, the mock reports TimedOut for the
        // silent stream. The driver cap then ends the loop with Eof.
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
        // The flush fetched the unknown output and seeded it into the model.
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

    fn long_help(path: &[&str]) -> String {
        let mut root = Cli::command();
        let mut command = &mut root;
        for name in path {
            command = command.find_subcommand_mut(name).unwrap();
        }
        let bin_name = std::iter::once("nirivana")
            .chain(path.iter().copied())
            .collect::<Vec<_>>()
            .join(" ");
        command.set_bin_name(bin_name);
        command.render_long_help().to_string()
    }

    #[test]
    fn root_long_help_matches_user_facing_text() {
        assert_eq!(
            long_help(&[]),
            concat!(
                "Save and restore Niri sessions\n",
                "\n",
                "Usage: nirivana <COMMAND>\n",
                "\n",
                "Commands:\n",
                "  probe     Read live session state and print it as JSON\n",
                "  check     Compare the folded model with fresh window and workspace requests\n",
                "  infer     Print the application instances inferred from the live session\n",
                "  snapshot  Capture the session in a versioned snapshot document\n",
                "  restore   Restore session state from a snapshot\n",
                "  apply     Open a named workspace preset from the configuration\n",
                "  daemon    Capture session changes and write snapshots\n",
                "  test      Run destructive and experimental restore test commands\n",
                "  help      Print this message or the help of the given subcommand(s)\n",
                "\n",
                "Options:\n",
                "  -h, --help\n",
                "          Print help\n",
            )
        );
    }

    #[test]
    fn restore_long_help_matches_user_facing_text() {
        assert_eq!(
            long_help(&["restore"]),
            concat!(
                "Restore session state from a snapshot.\n",
                "\n",
                "Reconstruct the recorded workspace layout, launch each application according to its policy, and place its windows on their recorded workspaces. Leave pre-existing and unmatched windows untouched.\n",
                "\n",
                "Usage: nirivana restore [OPTIONS]\n",
                "\n",
                "Options:\n",
                "  -i, --input <INPUT>\n",
                "          Read the snapshot from this path. The default is ~/.local/share/nirivana/session.json\n",
                "\n",
                "      --config <CONFIG>\n",
                "          Read configuration from this path. The default is $XDG_CONFIG_HOME/nirivana/config.toml\n",
                "\n",
                "  -h, --help\n",
                "          Print help (see a summary with '-h')\n",
            )
        );
    }

    #[test]
    fn apply_long_help_matches_user_facing_text() {
        assert_eq!(
            long_help(&["apply"]),
            concat!(
                "Open a named workspace preset from the configuration\n",
                "\n",
                "Usage: nirivana apply [OPTIONS] <PRESET>\n",
                "\n",
                "Arguments:\n",
                "  <PRESET>\n",
                "          Select a preset by name\n",
                "\n",
                "Options:\n",
                "      --var <KEY=VALUE>\n",
                "          Set a variable as KEY=VALUE. Repeat this option to set multiple variables\n",
                "\n",
                "      --no-focus\n",
                "          Do not focus the preset workspace after applying it\n",
                "\n",
                "      --config <CONFIG>\n",
                "          Read configuration from this path. The default is $XDG_CONFIG_HOME/nirivana/config.toml\n",
                "\n",
                "  -h, --help\n",
                "          Print help\n",
            )
        );
    }

    #[test]
    fn daemon_long_help_matches_user_facing_text() {
        assert_eq!(
            long_help(&["daemon"]),
            concat!(
                "Capture session changes and write snapshots.\n",
                "\n",
                "Fold the Niri event stream into the session model. Write a changed model at most once per configured interval. The default interval is 300 seconds.\n",
                "\n",
                "Usage: nirivana daemon [OPTIONS]\n",
                "\n",
                "Options:\n",
                "  -o, --output <OUTPUT>\n",
                "          Write snapshots to this path. The default is ~/.local/share/nirivana/session.json\n",
                "\n",
                "      --config <CONFIG>\n",
                "          Read configuration from this path. The default is $XDG_CONFIG_HOME/nirivana/config.toml\n",
                "\n",
                "  -h, --help\n",
                "          Print help (see a summary with '-h')\n",
            )
        );
    }

    #[test]
    fn test_restore_long_help_matches_user_facing_text() {
        assert_eq!(
            long_help(&["test", "restore"]),
            concat!(
                "Launch one application and place its window.\n",
                "\n",
                "Verify that the window reaches the target workspace at the requested size without changing focus.\n",
                "\n",
                "Usage: nirivana test restore [OPTIONS] --app-id <APP_ID> --command <COMMAND>\n",
                "\n",
                "Options:\n",
                "      --app-id <APP_ID>\n",
                "          Set the app_id of the window to place\n",
                "\n",
                "      --workspace-index <WORKSPACE_INDEX>\n",
                "          Set the target workspace index\n",
                "          \n",
                "          [default: 1]\n",
                "\n",
                "      --width-pct <WIDTH_PCT>\n",
                "          Set the recorded window width as a percentage of the working area\n",
                "\n",
                "      --height-pct <HEIGHT_PCT>\n",
                "          Set the recorded window height as a percentage of the working area\n",
                "\n",
                "      --command <COMMAND>\n",
                "          Command to spawn as one string. Nirivana splits the string on whitespace\n",
                "\n",
                "  -h, --help\n",
                "          Print help (see a summary with '-h')\n",
            )
        );
    }

    fn report_with_outcome(
        outcome: nirivana_restore::LaunchOutcome,
    ) -> nirivana_restore::LaunchReport {
        nirivana_restore::LaunchReport {
            app_id: Some("ghostty".into()),
            command: None,
            outcome,
        }
    }

    #[test]
    fn launch_outcome_lines_match_user_facing_text() {
        use nirivana_restore::{DistributeOutcome, LaunchOutcome};

        let cases = [
            (
                LaunchOutcome::Distributed(DistributeOutcome::Distributed {
                    placed: 3,
                    total: 3,
                }),
                "  ghostty: window placements 3/3",
            ),
            (
                LaunchOutcome::Distributed(DistributeOutcome::StreamEnded {
                    placed: 1,
                    total: 2,
                }),
                "  ghostty: event stream ended with window placements 1/2",
            ),
            (
                LaunchOutcome::Distributed(DistributeOutcome::TimedOut {
                    placed: 0,
                    total: 2,
                }),
                "  ghostty: window placement timed out at 0/2",
            ),
            (LaunchOutcome::Launched, "  ghostty: launched"),
            (
                LaunchOutcome::Skipped {
                    reason: "already running".into(),
                },
                "  ghostty: skipped: already running",
            ),
            (
                LaunchOutcome::Failed {
                    reason: "spawn failed".into(),
                },
                "  ghostty: failed: spawn failed",
            ),
        ];

        for (outcome, expected) in cases {
            assert_eq!(launch_outcome_line(&report_with_outcome(outcome)), expected);
        }

        let mut without_app_id = report_with_outcome(LaunchOutcome::Launched);
        without_app_id.app_id = None;
        assert_eq!(
            launch_outcome_line(&without_app_id),
            "  no app_id: launched"
        );
    }

    #[test]
    fn var_requires_key_value_syntax() {
        let error = apply("unused".into(), vec!["missing-equals".into()], false, None).unwrap_err();

        assert_eq!(
            error.to_string(),
            "--var requires KEY=VALUE. Received \"missing-equals\"."
        );
    }

    #[test]
    fn var_requires_a_non_empty_key() {
        let error = apply("unused".into(), vec!["=value".into()], false, None).unwrap_err();

        assert_eq!(
            error.to_string(),
            "--var requires a non-empty key. Received \"=value\"."
        );
    }
}
