use std::process::ExitCode;

use clap::{Parser, Subcommand};
use nirivana_ipc::niri_ipc::{Request, Response};
use nirivana_ipc::{IpcClient, SocketClient};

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
