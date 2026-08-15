use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use nirivana_ipc::niri_ipc::{Action, Event, Request, Response, WorkspaceReferenceArg};
use nirivana_ipc::{IpcClient, SocketClient};
use nirivana_model::Model;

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
        Command::Restore { input } => restore(input),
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
fn restore(input: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    let path = input.unwrap_or_else(nirivana_snapshot::default_path);
    let doc = nirivana_snapshot::load(&path)?;

    let config = nirivana_config::load(nirivana_config::default_path())?;

    let mut actions = SocketClient::connect()?;
    let mut events = SocketClient::connect()?;

    let report =
        nirivana_restore::restore(&mut actions, &mut events, &doc, &config, executable_exists)?;
    println!(
        "reconstructed {} workspace(s), handled {} application(s)",
        report.reconstructed_workspaces,
        report.launches.len()
    );

    for launch in &report.launches {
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
            ) => {
                println!("  {app}: timed out waiting for windows after {placed}/{total} window(s)")
            }
            nirivana_restore::LaunchOutcome::Skipped { reason } => {
                println!("  {app}: skipped ({reason})")
            }
            nirivana_restore::LaunchOutcome::Failed { reason } => {
                println!("  {app}: failed ({reason})")
            }
        }
    }
    Ok(())
}

/// Whether a command's executable still exists (EC-007).
fn executable_exists(exe: &str) -> bool {
    nirivana_launch::executable_exists(exe)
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

    let launch = nirivana_restore::Launch {
        app_id: args.app_id,
        command,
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
    use nirivana_testkit::fixtures::window;
    use nirivana_testkit::mock::MockIpc;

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
