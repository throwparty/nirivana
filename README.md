# Nirivana

Session save and restore for Niri.

## Installation

From this repository:

```sh
nix build ./nix#default
# binary at ./result/bin/nirivana
```

## Usage

`nirivana` talks to a running Niri session over its IPC socket.

- `nirivana snapshot` — capture the live session to the versioned snapshot
  document (default `~/.local/share/nirivana/session.json`).
- `nirivana restore` — recreate a snapshot's session state: reconstruct the
  recorded workspace layout, launch each recorded application according to its
  policy, and distribute its windows to their recorded workspaces.
  Pre-existing and unmatched windows are left untouched.
- `nirivana apply <preset>` — open a named workspace preset from the config,
  substituting `{variable}` values supplied with `--var`. The workspace is
  created if needed and focused afterwards unless `--no-focus` is passed.
- `nirivana daemon` — capture loop that folds the Niri event stream and writes
  the snapshot at most once per `snapshot_interval_secs`, only when the model
  changed.

Lower-level commands: `nirivana probe windows|workspaces|outputs|events` dumps
live state, `nirivana infer` prints the application instances that would be
inferred from the session, and `nirivana test` exposes destructive commands for
the restore test cycle.

### Vicinae

With `nirivana` on Vicinae's `PATH`, install the launcher command:

```sh
cd extensions/vicinae
npm ci
npm run build
```

Open **Apply Workspace Preset** in Vicinae. The command reads the preset list
from the Nirivana config on first use. Choose **Reload Presets** (`Ctrl+R`)
after editing the config. Presets with variables have one form field per variable.
Opening a saved combination fills the form with its values. Choose **Enter New
Values** for a blank form. The extension saves complete combinations
after `nirivana apply` exits successfully. Each use contributes to the
combination's rank, with its weight halving every seven days. Reloading presets
keeps this history. A saved combination can be removed from its action panel.
A combination is shown only when its variable names still match the preset.

## Configuration

Nirivana reads `config.toml` in the `nirivana` directory under the XDG config
directory (`~/.config/nirivana/config.toml` on Linux). A missing file is a
no-op config.

```toml
# Per-app_id launch policy and command overrides. Quote app_ids containing dots.
[applications."com.mitchellh.ghostty"]
command = ["ghostty", "--working-directory", "/home/me/Code"]
policy = "single"
cwd = "/home/me/Code"

[applications."com.mitchellh.ghostty".env]
TERM = "xterm-256color"

[applications.firefox]
command = ["firefox"]
policy = "session"

# Seconds to wait for an application's windows during restore before abandoning
# it and continuing.
restore_timeout_secs = 30

# Minimum seconds between daemon snapshot writes. Only models whose state
# changed since the previous write produce a write.
snapshot_interval_secs = 300

# A named workspace preset. `index` is the 1-based position on the output.
[[presets]]
name = "agentkit"
workspace = "agentkit"
output = "eDP-1"
index = 2

[[presets.windows]]
command = ["ghostty", "--working-directory", "{root}"]
cwd = "{root}"
size = [0.5, 0.5]

[[presets.windows]]
command = ["zed", "{root}"]
size = [0.5, 0.5]

[[presets.windows]]
command = ["firefox", "--new-window", "{url}"]
app_id = "firefox"
policy = "session"
```

- `[applications.<app_id>]` — `command` is an argv array; no shell
  interpretation or whitespace splitting is performed. It is optional: omit it
  to keep the inferred executable and only set a policy or launch environment.
  `cwd` and `env` set the launch directory and environment. `policy` defaults
  to `single`:

  - `single` — launch once and place every recorded window (the default).
  - `session` — skip the launch when a window with this `app_id` is already
    open; otherwise launch once and let the application restore itself. Its
    windows are not placed.
  - `per-window` — launch once per recorded window and place the window each
    launch produces.
  - `ignore` — never launch or place this application.

- `[[presets]]` — a named workspace layout. `workspace` is required; `output`
  and `index` are optional. Each `[[presets.windows]]` entry is launched once,
  in order, and its window is placed on the preset workspace. `app_id` is used
  for `session` detection and as a matching fallback. `size` is
  `[width, height]` as fractions of the working area. `{variable}` placeholders
  in commands, `cwd`, `env` values, `workspace`, and `output` are supplied by
  `nirivana apply --var key=value`.

- `restore_timeout_secs` — restore waits up to this long per application, then
  moves on.
- `snapshot_interval_secs` — the daemon's minimum write cadence.
- Unknown keys are tolerated for forward compatibility.

## Restore

Restore is non-destructive: it reconstructs workspace layout by name and
position (never by ephemeral workspace id), then launches each recorded
application according to its policy and places its windows. Applications whose
executable no longer exists (e.g. a /nix/store path gone after an upgrade) are
skipped, and those that time out waiting for windows are reported and left
behind. The summary covers every application: placed windows, timeouts, skips,
failures, and workspaces that could not be matched or created.

Flatpak applications record their sandbox executable (for example
`/app/lib/thunderbird/thunderbird-bin`), which does not exist on the host, so
give them an explicit command such as `command = ["flatpak", "run",
"org.mozilla.thunderbird"]`.

Launches are correlated with their windows by process identity (the child pid,
its descendants, and a launch marker) with `app_id` as a fallback, rather than
relying on launch order alone.

## Development

```sh
direnv exec . cargo test
direnv exec . cargo clippy --all-targets --all-features -- -D warnings
```
