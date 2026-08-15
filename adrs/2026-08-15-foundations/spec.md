# Nirivana Session Management

**Status:** draft  **Created:** 2026-08-15  **Author:** Luke Carrier

Nirivana is a daemon that runs alongside the Niri window manager, connected to its IPC interface, and provides session management: it periodically snapshots outputs, their workspaces, and the windows on them (and the applications that spawned those windows), and on demand relaunches and repositions applications. This ADR records the capture model, the session document schema, and the restore strategy. Key design decisions were reached through the align process and grounded in research against a live niri IPC socket.

Prior art is nirinit's session.json: a flat, denormalised list of windows, each repeating launch_command and workspace fields. It cannot represent one launch that produces several windows (e.g. a browser). Nirivana instead normalises the document into outputs, workspaces, applications, and windows. An application instance is the set of windows sharing one pid, since niri exposes pid per window and real sessions group windows this way (one firefox process owns five windows; a single-process ghostty owns five more).

Niri's IPC does not expose launch commands, so the default launch command is inferred from /proc/<pid>/exe; per-app_id configuration overrides route to custom commands and support application-specific restore behaviour. Because niri has no spawn-at-workspace action, restore spawns applications on the current workspace and moves each appearing window to its recorded workspace with focus: false, so the user is never exposed to workspace switches.


```mermaid
sequenceDiagram
    participant N as niri compositor
    participant D as nirivana daemon
    D->>N: connect, request event-stream
    N-->>D: full state up-front + WindowOpenedOrChanged
    Note over D: model updated, mark dirty
    loop every interval (300s default) while dirty
        D->>D: write snapshot atomically
    end
    rect rgb(240,240,255)
    Note over D,N: restore (snapshot / restore subcommands)
    D->>D: load snapshot, resolve launch commands
    loop for each application record
        D->>N: action spawn &lt;command&gt;
    end
    loop for each appearing window
        N-->>D: WindowOpenedOrChanged
        D->>D: match window to pending record (FIFO by app_id)
        D->>N: move-window-to-workspace (focus: false)
        D->>N: set window size (as proportion of working area) / floating state
    end
    end

```


## Problem

Niri provides no session management, and prior art (nirinit) records sessions in a flat format that cannot represent multi-window applications or survive executable changes between upgrades.

## Goals

- Normalised, versioned session document keyed outputs -> workspaces -> windows, with applications stored separately
- Event-driven capture with infrequent disk writes (model changes committed at most once per interval)
- Reliable restore both into a fresh session and into the current session, driven by testable CLI subcommands
- One launch per application instance, with multi-window applications positioned as their windows appear

## Non-goals

- Managing niri configuration, key bindings, or startup spawns
- Persisting or restoring window titles
- Restoring exact pixel positions of floating windows in v1
- Capturing or restoring the argument vector of launched applications (only the executable path is inferred)


## Functional Requirements

### FR-001: Snapshot session state

Capture the full session state from the niri IPC interface: outputs, workspaces keyed by (output name, per-output workspace index), windows, and application instances.

**Slug:** `snapshot-session-state`

### FR-002: Event-driven model

While running as a daemon, subscribe to the niri event stream and maintain an in-memory model of the session; never poll niri for state. Outputs are the one exception: they have no event, so they are seeded once at connect and re-fetched only when the model references an unknown output.

**Slug:** `event-driven-model`

### FR-003: Debounced atomic writes

Write the snapshot document to disk at most once per configured interval (default 300s) and only when the model has changed; write atomically via temporary file and rename.

**Slug:** `debounced-snapshot-writes`

### FR-004: Launch command inference

By default, derive the launch command for an application instance from the real executable path of the process that owns its windows, via /proc/<pid>/exe.

**Slug:** `launch-command-inference`

### FR-005: Per-app launch command overrides

The configuration maps app_id values to custom launch commands; overrides take precedence over inference and enable application-specific restore behaviour.

**Slug:** `launch-command-overrides`

### FR-006: Restore without focus stealing

Restore launches each recorded application once, then as each window appears positions it on its recorded output and workspace (creating or renaming workspaces as needed) using moves that never change the focused workspace (focus: false). Window sizes are applied as proportions of the working area, not absolute pixels; sizes recorded by an earlier session remain meaningful after output resolution or scale changes.

**Slug:** `restore-without-focus-stealing`

### FR-007: Window-to-application matching

Match windows that appear after a launch to the oldest pending application record with the same app_id (FIFO); leave unmatched or unexpected windows untouched.

**Slug:** `window-application-matching`

### FR-008: CLI subcommands

Expose subcommands alongside daemon mode: snapshot (write current session state to disk), close-windows (close all open windows), and restore (recreate a snapshot's state in the current session).

**Slug:** `cli-subcommands`

### FR-009: Restore failure tolerance

If a launched application does not produce its recorded windows within a timeout, continue restoring the remaining applications and report the failure.

**Slug:** `restore-failure-tolerance`

## Non-functional Requirements

### NFR-001: Capture efficiency

No disk write more often than the configured interval and no IPC polling; the model is only ever derived from the event stream, except that outputs are seeded from a one-time Request::Outputs at connect and re-fetched on demand when the model references an unknown output (niri has no outputs event).

**Slug:** `capture-efficiency`

### NFR-002: Focus stability

Restoring must never change the user's focused workspace or output; all placement happens with focus-preserving moves.

**Slug:** `focus-stability`

### NFR-003: Testability

Core logic (model folding, launch inference, matching, restore planning) runs against a mock IPC transport imitating the niri interface; integration runs against a real nested niri session as a winit window.

**Slug:** `testability`

### NFR-004: Schema versioning

Snapshot documents carry a schema version; readers tolerate unknown fields and variants for forward compatibility, matching niri-ipc's own compatibility stance.

**Slug:** `schema-versioning`

### NFR-005: Idempotent restore

Restoring from the same snapshot twice yields the same end state; restore only manages windows it launched.

**Slug:** `idempotent-restore`

## Acceptance Criteria

### AC-001: Snapshot write cadence

With a model change present, a snapshot is written no more than once per interval; with no change, nothing is written between intervals.

**Slug:** `snapshot-write-cadence`

### AC-002: Capture round-trip

After snapshot, then close-windows, then restore, niri msg --json windows matches the snapshot's windows by output, workspace, application, and size (as a proportion of the working area).

**Slug:** `capture-round-trip`

### AC-003: Multi-window single launch

An application with several windows (e.g. a browser) is restored with a single launch, with each window placed on its recorded workspace.

**Slug:** `multi-window-single-launch`

### AC-004: Focus preservation

The focused workspace never changes during a restore.

**Slug:** `focus-preservation`

### AC-005: Override routing

With an app_id-to-command override in the configuration, restore launches the overridden command rather than the inferred executable.

**Slug:** `override-routing`

### AC-006: Unmatched windows left alone

Windows that appear during restore but are not in the snapshot are left untouched.

**Slug:** `unmatched-windows-left-alone`

### AC-007: Fresh-session restore

Restore against a fresh niri session recreates workspaces (including recorded names) and places windows, matching the snapshot's workspace identity.

**Slug:** `fresh-session-restore`

## Edge Cases

### EC-001: Unattributable windows

Windows without a pid (e.g. xdg-desktop-portal dialogs) are excluded from the snapshot and never restored, since no launch command or instance can be attributed to them.

**Slug:** `unattributable-windows`
### EC-002: Shared app_id

Two application records with the same app_id (e.g. two browser profiles) are matched by FIFO; if matching remains ambiguous, restore proceeds and logs the ambiguity.

**Slug:** `shared-app-id`
### EC-003: Single-instance applications

Relaunching a single-instance application (e.g. ghostty --gtk-single-instance) may not open new windows; the windows it does open are assigned to pending records in order and any shortfall is reported.

**Slug:** `single-instance-applications`
### EC-004: Missing output

If a recorded output is not connected at restore time, its workspaces are skipped and reported rather than guessed onto another output.

**Slug:** `missing-output`
### EC-005: Failed launch

A launch that never yields its recorded windows within the timeout is abandoned, reported, and the restore continues.

**Slug:** `failed-launch`
### EC-006: Extra windows

Windows appearing during restore with no matching pending record are left in place.

**Slug:** `extra-windows`
### EC-007: Stale executable paths

Inferred executable paths under /nix/store or similar immutable stores may not exist after an upgrade; the configuration override is the supported remedy, and restore skips applications whose resolved command no longer exists.

**Slug:** `stale-executable-paths`
### EC-008: Stale snapshot

Restoring a snapshot into a session that already contains windows leaves pre-existing windows alone and only manages the windows it launches.

**Slug:** `stale-snapshot`

