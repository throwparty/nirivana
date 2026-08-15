# Nirivana Session Management — Implementation Plan

## Approach

Build nirivana as a Rust workspace: a thin, tolerant IPC layer over niri's JSON protocol, a pure model core that folds event-stream events into session state, and a snapshot module that writes a versioned document at most once per interval when the model changed. Daemon mode runs the capture loop; the snapshot, close-windows, and restore subcommands reuse the same core to drive the capture-teardown-restore cycle. The IPC boundary is a trait so unit tests run against a scripted mock, and integration runs against a real nested niri session.

## Architecture

nirivana is a single binary with four subcommands plus daemon mode. The core is layered: the ipc component owns the $NIRI_SOCKET connection and defines tolerant serde types for the niri protocol (unknown fields and unknown event variants are ignored, per niri's own compatibility guidance). The model component is pure data: outputs, workspaces, windows, and application instances (pid groups); fold(event) updates it and reports whether anything changed. Workspaces are keyed internally by stable id (the only key events reference, per niri's own state helpers) and exposed grouped by output name and per-output workspace index for serialization. Because niri has no outputs event, outputs are seeded from a one-time Request::Outputs at connect and re-fetched on demand whenever the model references an output it does not yet know. The snapshot component serializes the model to a versioned JSON document with atomic writes. The launch component infers executable paths from /proc/<pid>/exe and applies per-app_id configuration overrides. The restore component plans and executes: spawn each application once, match appearing windows FIFO by app_id, ensure recorded workspaces exist, and place windows with focus: false.


```mermaid
flowchart LR
    subgraph Niri
        S[Niri IPC socket]
    end
    subgraph Nirivana
        CLI[cli: daemon / snapshot / close-windows / restore]
        IPC[ipc: tolerant JSON-lines client]
        MODEL[model: session state]
        SNAP[snapshot: versioned document]
        LAUNCH[launch: exe inference + overrides]
        RESTORE[restore: spawn + match + move]
        CFG[config: interval, overrides]
        TK[testkit: mock IpcClient]
    end
    subgraph FS
        SS[(session.json)]
        CF[(config.toml)]
        PROC[/proc/&lt;pid&gt;/exe]
    end
    S <--> IPC
    CLI --> IPC
    CLI --> CFG
    IPC --> MODEL
    MODEL --> SNAP
    SNAP --> SS
    CFG --> LAUNCH
    PROC --> LAUNCH
    LAUNCH --> RESTORE
    RESTORE --> IPC
    RESTORE --> SNAP
    MODEL --> RESTORE
    TK -. unit tests .-> IPC

```

## Technologies

| Technology | Role |
|------------|------|
| Rust | Implementation language; serde ecosystem and alignment with niri's own tooling |
| serde + serde_json | (De)serialization for the session document and IPC messages, with tolerance for unknown fields and variants |
| std::os::unix::net::UnixStream | Niri IPC transport; a single reader thread suffices, no async runtime |
| clap | CLI parsing for the daemon and subcommands |
| toml | Configuration parsing |
| cargo test + bash | Unit tests against the mock transport; a bash harness drives a nested niri session for integration tests (local runs; CI deferred) |

## Components

### ipc

Tolerant JSON-lines client for the niri IPC socket

Connects to $NIRI_SOCKET over UnixStream. Request, Reply, Event, Window, Workspace, and Output types are defined locally with serde so unknown enum variants and struct fields deserialize as ignored, matching niri's backwards-compatibility stance (NFR-004). Exposes an IpcClient trait with request() and an event stream, so the model and restore never depend on the socket (FR-001, FR-002).


### model

Pure in-memory session state

Outputs (seeded once at connect and re-fetched on demand, since niri has no outputs event); workspaces keyed internally by stable id, grouped for serialization by output name plus per-output workspace index; windows; application instances (sets of windows sharing a pid). fold(event) applies an event and returns whether the state changed (dirty flag). No IO; fully unit-testable (FR-001, FR-002, NFR-001).


### snapshot

Versioned session document

Serializes the model to JSON as {version, outputs, workspaces, applications, windows}; writes atomically via temp file plus rename; load tolerates unknown fields for forward compatibility (FR-003, NFR-001, NFR-004).


### launch

Launch command resolution

Groups captured windows by pid into application instances; infers the launch command by reading the real executable path via /proc/<pid>/exe (FR-004); applies per-app_id overrides from config, which take precedence (FR-005). Windows without a pid are excluded from instances and never restored (EC-001). Interpreter-wrapped executables (e.g. python wrappers) infer poorly and are the documented case for overrides (EC-007).


### restore

Restore planner and executor

Loads a snapshot; resolves launch commands via launch; spawns each application once through Action::Spawn; matches appearing windows to the oldest pending record with the same app_id (FIFO, FR-007); ensures recorded workspaces exist on their outputs by renaming and repositioning (FR-006); places windows with focus: false moves, applies size (as a proportion of the working area) and floating state, and never changes the focused workspace (NFR-002). Tracks a per-application placement timeout, reporting failures and continuing (FR-009). Only manages windows it launched; pre-existing and unmatched windows are left alone (NFR-005, EC-006, EC-008). Handles shared app_id and single-instance applications by ordered assignment with reported shortfalls (EC-002, EC-003); skips workspaces on disconnected outputs (EC-004); abandons launches that never yield windows (EC-005).


### config

Daemon and restore configuration

TOML file at $XDG_CONFIG_HOME/nirivana/config.toml: capture interval (default 300s), restore timeout, and an [applications] map of app_id to launch command overrides (FR-003, FR-005).


### cli

Subcommands: daemon, snapshot, close-windows, restore

clap-based entry point. daemon runs the capture loop (event stream, dirty flag, interval writes); snapshot forces a capture and writes the document immediately; close-windows closes every open window via Action::CloseWindow; restore recreates a snapshot in the current session (FR-008).


### testkit

Mock IPC and integration harness

A scripted IpcClient implementation that replays recorded event sequences and captures issued actions, used by unit tests for model folding, launch inference, and restore planning (NFR-003). A bash harness boots a real nested niri session as a winit window, seeds fixture applications, and runs the snapshot, close-windows, and restore cycle against it, asserting the resulting state via niri msg --json (AC-002, AC-003, AC-007).


## Data Flow

Capture: the daemon connects to the niri socket, requests an event stream, and receives the full current state up-front followed by incremental events. Each event folds into the model; if the state changed, a dirty flag is set. A timer wakes every interval (300s by default) and, only when dirty, serializes the model and writes the snapshot atomically, clearing the flag. Restore: load the snapshot, resolve each application's launch command (override or inferred executable), spawn each application once via the IPC action, then react to appearing windows: match each to the next unplaced window of the oldest pending application with the same app_id, ensure the recorded workspace exists (create/rename/reposition as needed), and move the window there with focus: false, applying recorded size (as a proportion of the working area) and floating state. Once all of an application's windows are placed, its record is complete; launches that exceed the placement timeout are reported and skipped.


## Deployment

nirivana runs as a user daemon within the niri session, started via niri's spawn-at-startup or a systemd user service. It reads $NIRI_SOCKET, writes state to ~/.local/share/nirivana/session.json, and reads configuration from ~/.config/nirivana/config.toml. Restore is invoked by the user (or a session-start hook once stable) via the restore subcommand, and can target the current session or a fresh one. Integration tests run locally against a nested niri winit session; CI automation is deferred until the Xvfb question is resolved.

