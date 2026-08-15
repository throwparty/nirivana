use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use nirivana_ipc::niri_ipc::{Event, Request, Response};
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
