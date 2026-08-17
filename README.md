# Nirivana

Session save and restore for Niri.

## Installation

From this repository:

```sh
nix build nix#default
# binary at ./result/bin/nirivana
```

## Usage

`nirivana` talks to a running Niri session over its IPC socket.

- `nirivana snapshot` — capture the live session to the versioned snapshot
  document (default `~/.local/share/nirivana/session.json`).
- `nirivana restore` — recreate a snapshot's session state: reconstruct the
  recorded workspace layout, spawn each recorded application once, and
  distribute its windows to their recorded workspaces. Pre-existing and
  unmatched windows are left untouched.
- `nirivana daemon` — capture loop that folds the Niri event stream and writes
  the snapshot at most once per `snapshot_interval_secs`, only when the model
  changed.

Lower-level commands: `nirivana probe windows|workspaces|outputs|events` dumps
live state, `nirivana infer` prints the application instances that would be
inferred from the session, and `nirivana test` exposes destructive commands for
the restore test cycle.

## Configuration

Nirivana reads `config.toml` in the `nirivana` directory under the XDG config
directory (`~/.config/nirivana/config.toml` on Linux). A missing file is a
no-op config.

```toml
# Launch command overrides, keyed by app_id. These take precedence over
# executables inferred from /proc/<pid>/exe; useful for interpreter-wrapped
# executables whose /proc link does not describe the real command.
[applications]
libreoffice = "soffice --writer"
inkscape = "inkscape --batch-process"
firefox = "firefox --class office"

# Seconds to wait for an application's recorded windows during restore before
# abandoning it and continuing.
restore_timeout_secs = 30

# Minimum seconds between daemon snapshot writes. Only models whose state
# changed since the previous write produce a write.
snapshot_interval_secs = 300
```

- `[applications]` — map `app_id` to a launch command. Overrides always win
  over inferred paths, and let an application restart even when inference
  failed.
- `restore_timeout_secs` — restore waits up to this long per application, then
  moves on.
- `snapshot_interval_secs` — the daemon's minimum write cadence.
- Unknown keys are tolerated for forward compatibility.

## Restore

Restore is non-destructive: it reconstructs workspace layout, then spawns each
recorded application and places its windows. Applications whose executable no
longer exists (e.g. a /nix/store path gone after an upgrade) are skipped, and
those that time out waiting for windows are reported and left behind. The
summary covers every application: placed windows, timeouts, skips, and
failures.

## Development

```sh
direnv exec . cargo test
direnv exec . cargo clippy --all-targets --all-features -- -D warnings
```
