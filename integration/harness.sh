#!/usr/bin/env bash
# Run the T-015 nested Niri integration harness.
#
# Start nested Niri as a winit window inside the current Niri session. Build the
# fixture in integration/fixture and seed a deterministic multi-window
# application. Run snapshot, close-windows, and restore in sequence. Use JSON
# from `niri msg` to assert these conditions:
#
#   * Restored windows match the snapshot's output, workspace, application, and
#     size as a proportion of the working area. See AC-002 and AC-003.
#   * Restore never changes the focused workspace. See AC-004.
#
# Exit nonzero on any mismatch. Warn about and remove stale Wayland sockets from
# crashed runs. A socket with a listener indicates another run, so fail unless
# the caller passes --force. Read the nested Niri config from
# integration/nested-config.kdl. Write a staged restore config whose app_id
# override launches the same number of fixture windows as the snapshot recorded.

set -euo pipefail

# Resolve paths.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
CONFIG="$SCRIPT_DIR/nested-config.kdl"
FIXTURE_MANIFEST="$SCRIPT_DIR/fixture/Cargo.toml"
# Record whether the VM test or CI supplied prebuilt binaries. Default paths do
# not count as supplied binaries. A local run without environment variables must
# still build with cargo.
FIXTURE_BIN_PROVIDED="${FIXTURE_BIN+x}"
NIRIVANA_BIN_PROVIDED="${NIRIVANA_BIN+x}"
FIXTURE_BIN="${FIXTURE_BIN:-$SCRIPT_DIR/fixture/target/debug/nirivana-fixture}"
NIRIVANA_BIN="${NIRIVANA_BIN:-$ROOT_DIR/target/debug/nirivana}"
NIRI_BIN="${NIRI_BIN:-$(command -v niri)}"

FIXTURE_APP_ID="${FIXTURE_APP_ID:-com.test.nirivana-fixture}"
WINDOW_COUNT="${WINDOW_COUNT:-3}"
RESTORE_TIMEOUT="${RESTORE_TIMEOUT:-30}"
BOOT_TIMEOUT="${BOOT_TIMEOUT:-30}"

RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
STAGE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/nirivana-harness.XXXXXX")"
NESTED_LOG="$STAGE_DIR/nested.log"
SNAPSHOT="$STAGE_DIR/session.json"
CONFIG_HOME="$STAGE_DIR/config"
ACTUAL_JSON="$STAGE_DIR/actual.json"
EXPECTED_JSON="$STAGE_DIR/expected.json"
NESTED_WL=""
NESTED_IPC=""
NESTED_PID=""

FORCE=0
for arg in "$@"; do
    case "$arg" in
        --force) FORCE=1 ;;
        *) fail "unknown argument: $arg. Expected --force." ;;
    esac
done

fail() {
    echo "harness: FAIL: $*" >&2
    exit 1
}

# Return whether a Unix socket path has a listener. `ss -xlH` omits stale socket
# files that remain in the directory without listeners. Match the path exactly
# with surrounding whitespace so wayland-2 does not match wayland-20.
socket_alive() {
    local path="$1"
    ss -xlH 2>/dev/null | grep -q " ${path} "
}

# Guard against leftover and concurrent runs. The nested session binds the
# lowest free wayland-N socket. The host compositor already owns one, so another
# wayland-N socket with a listener indicates another nested Niri session. A stale
# socket from a crashed run has no listener and forces later runs to use higher
# socket numbers.
HOST_WL="${WAYLAND_DISPLAY:-}"
for n in $(seq 1 32); do
    sock="$RUNTIME_DIR/wayland-$n"
    [[ -e "$sock" ]] || continue
    [[ "$sock" == "$RUNTIME_DIR/$HOST_WL" ]] && continue
    if socket_alive "$sock"; then
        if (( FORCE )); then
            echo "harness: WARNING: $sock is active. Continuing because --force was supplied."
        else
            fail "$sock is active and another test may be running. Pass --force to override."
        fi
    else
        echo "harness: WARNING: removing stale socket $sock from a previous run"
        rm -f "$sock" "$sock.lock"
    fi
done

cleanup() {
    if [[ -n "$NESTED_PID" ]]; then
        kill "$NESTED_PID" 2>/dev/null || true
        wait "$NESTED_PID" 2>/dev/null || true
    fi
    rm -rf "$STAGE_DIR"
}
trap cleanup EXIT

# Build the fixture and nirivana.

echo "harness: building fixture"
if [[ -n "$FIXTURE_BIN_PROVIDED" && -x "$FIXTURE_BIN" ]]; then
    echo "harness: using prebuilt fixture binary at $FIXTURE_BIN without a cargo build"
else
    cargo build --manifest-path "$FIXTURE_MANIFEST" >/dev/null
fi

if [[ ! -x "$FIXTURE_BIN" ]]; then
    fail "fixture binary not found at $FIXTURE_BIN"
fi
if [[ -n "$NIRIVANA_BIN_PROVIDED" && -x "$NIRIVANA_BIN" ]]; then
    echo "harness: using prebuilt nirivana binary at $NIRIVANA_BIN without a cargo build"
else
    cargo build --manifest-path "$ROOT_DIR/Cargo.toml" -p nirivana >/dev/null
fi
if [[ ! -x "$NIRIVANA_BIN" ]]; then
    fail "nirivana binary not found at $NIRIVANA_BIN"
fi

# Map the fixture's app_id to a command that opens the recorded number of
# windows. The single policy spawns once and matches windows by process identity
# or app_id. Without this override, restore would run only the inferred
# executable and could not recreate every fixture window.
mkdir -p "$CONFIG_HOME/nirivana"
cat >"$CONFIG_HOME/nirivana/config.toml" <<EOF
restore_timeout_secs = $RESTORE_TIMEOUT

[applications."$FIXTURE_APP_ID"]
command = ["$FIXTURE_BIN", "--count", "$WINDOW_COUNT", "--app-id", "$FIXTURE_APP_ID"]

[[presets]]
name = "fixture-preset"
workspace = "preset"

[[presets.windows]]
command = ["$FIXTURE_BIN", "--count", "1", "--app-id", "$FIXTURE_APP_ID"]

[[presets.windows]]
command = ["$FIXTURE_BIN", "--count", "1", "--app-id", "$FIXTURE_APP_ID"]
EOF

# Boot nested Niri as a winit window.

# The Cargo-built fixture has no RUNPATH, so winit cannot load
# libwayland-client or libxkbcommon on NixOS and reports NoWaylandLib or
# XKBNotFound. Nested Niri finds both libraries through its own RUNPATH. Export
# only those library directories so `niri msg action spawn` passes them to the
# seed and restore processes. Exporting Niri's full RUNPATH would also expose
# its glibc and crash the fixture.
NIRI_RUNPATH="$(readelf -d "$(readlink -f "$NIRI_BIN")" 2>/dev/null |
    sed -n 's/.*Library runpath: \[\(.*\)\].*/\1/p')"
CLIENT_LIB_DIRS="$(printf '%s\n' "$NIRI_RUNPATH" | tr ':' '\n' |
    grep -Ei 'wayland|xkbcommon' |
    sort -u)"
if [[ -z "$CLIENT_LIB_DIRS" ]]; then
    CLIENT_LIB_DIRS="$(find /nix/store -path '*/lib/libwayland-client.so.0' -printf '%h\n' 2>/dev/null | head -1)"
fi
[[ -n "$CLIENT_LIB_DIRS" ]] || fail "could not resolve wayland/xkbcommon library dirs"
export LD_LIBRARY_PATH="$(printf '%s' "$CLIENT_LIB_DIRS" | tr '\n' ':')${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

echo "harness: booting nested niri"
NIRI_LOG=trace "$NIRI_BIN" -c "$CONFIG" >"$NESTED_LOG" 2>&1 &
NESTED_PID=$!

# The nested session selects a Wayland socket such as wayland-2 or wayland-3
# and an IPC path. Niri logs both paths at startup, so parse them from the log.
deadline=$((SECONDS + BOOT_TIMEOUT))
while :; do
    if ! kill -0 "$NESTED_PID" 2>/dev/null; then
        cat "$NESTED_LOG" >&2
        fail "nested niri exited during boot"
    fi

    NESTED_WL="$(sed -n 's/.*listening on Wayland socket: \([^ ]*\).*/\1/p' "$NESTED_LOG" | tail -1)"
    NESTED_IPC="$(sed -n 's/.*IPC listening on: \([^ ]*\).*/\1/p' "$NESTED_LOG" | tail -1)"

    if [[ -n "$NESTED_WL" && -n "$NESTED_IPC" ]]; then
        break
    fi
    if ((SECONDS > deadline)); then
        cat "$NESTED_LOG" >&2
        fail "timed out waiting for nested niri sockets"
    fi
    sleep 0.2
done

[[ -S "$RUNTIME_DIR/$NESTED_WL" ]] || fail "wayland socket $NESTED_WL missing"
[[ -S "$NESTED_IPC" ]] || fail "IPC socket $NESTED_IPC missing"
echo "harness: nested session on wayland=$NESTED_WL ipc=$NESTED_IPC"

# Define helpers that target the nested session.

nmsg() {
    NIRI_SOCKET="$NESTED_IPC" "$NIRI_BIN" msg -j "$@"
}

nirivana() {
    NIRI_SOCKET="$NESTED_IPC" WAYLAND_DISPLAY="$NESTED_WL" XDG_CONFIG_HOME="$CONFIG_HOME" \
        "$NIRIVANA_BIN" "$@"
}

wait_for_window_count() {
    local expected="$1"
    local deadline=$((SECONDS + BOOT_TIMEOUT))
    local count
    while :; do
        count="$(nmsg windows | jq 'length')"
        if ((count >= expected)); then
            return 0
        fi
        if ((SECONDS > deadline)); then
            fail "window wait timed out: expected $expected, found $count"
        fi
        sleep 0.2
    done
}

# Seed the fixture with one launch and N windows. See AC-003.

echo "harness: seeding $FIXTURE_APP_ID with $WINDOW_COUNT windows in one launch"
nmsg action spawn -- "$FIXTURE_BIN" --count "$WINDOW_COUNT" --app-id "$FIXTURE_APP_ID" >/dev/null

wait_for_window_count "$WINDOW_COUNT"

# Put each fixture window on its own named workspace so the test can compare
# each workspace after the round trip. Move windows by id with focus: false.
# Niri indexes workspaces from 1 to N.
i=1
for wid in $(nmsg windows | jq -r '.[].id' | sort -n); do
    nmsg action move-window-to-workspace "$i" --window-id "$wid" --focus false >/dev/null
    nmsg action set-workspace-name "ws$i" --workspace "$i" >/dev/null
    i=$((i + 1))
done

# Focus workspace 1 so we can assert it never changes during restore.
nmsg action focus-workspace 1 >/dev/null
sleep 0.5

# Snapshot the seeded session.

echo "harness: snapshotting nested session"
nirivana snapshot --output "$SNAPSHOT" >/dev/null
[[ -s "$SNAPSHOT" ]] || fail "snapshot not written"

# Close every window, then restore.

echo "harness: closing all windows for the destructive restore test"
nirivana test close-windows >/dev/null

focused_before="$(nmsg workspaces | jq -r '.[] | select(.is_focused) | .idx')"

echo "harness: restoring from snapshot"
nirivana restore --input "$SNAPSHOT" >"$STAGE_DIR/restore.log" 2>&1 ||
    { cat "$STAGE_DIR/restore.log" >&2; fail "restore reported failure"; }

focused_after="$(nmsg workspaces | jq -r '.[] | select(.is_focused) | .idx')"
echo "harness: focused workspace before=$focused_before after=$focused_after"
[[ "$focused_before" == "$focused_after" ]] || fail "focused workspace changed during restore"

wait_for_window_count "$WINDOW_COUNT"

# Assert that restored windows match the snapshot.

nmsg windows >"$ACTUAL_JSON"
nmsg workspaces >"$STAGE_DIR/workspaces.json"
nmsg outputs >"$STAGE_DIR/outputs.json"

# Build an expected record for every window in the snapshot. Include its output,
# workspace name, app_id, width, and height. Express size as a fraction of the
# output's logical size. Normalize live windows to the same records. Live windows
# have no workspace name, so join workspaces by workspace id. Compare the records
# as sorted multisets.
build_expected() {
    jq -n \
        --slurpfile doc "$SNAPSHOT" '
        $doc[0] as $d |
        [
            $d.workspaces | to_entries[] as $o | $o.value | to_entries[] as $ws |
            $ws.value.window_ids[] as $wid |
            $d.windows[($wid | tostring)] as $w |
            {
                output: $o.key,
                workspace: ($ws.value.name // ("ws" + ($ws.key | tostring))),
                app_id: ($w.app_id // "unknown"),
                w: (($w.layout.window_size[0] / $d.outputs[$o.key].logical.width) * 100 | round / 100),
                h: (($w.layout.window_size[1] / $d.outputs[$o.key].logical.height) * 100 | round / 100),
            }
        ] | sort'
}

build_actual() {
    jq -n \
        --slurpfile windows "$ACTUAL_JSON" \
        --slurpfile ws "$STAGE_DIR/workspaces.json" \
        --slurpfile outs "$STAGE_DIR/outputs.json" '
        ($ws[0] | map({key: (.id | tostring), value: .}) | from_entries) as $wsm |
        ($outs[0] | map({key: .name, value: .}) | from_entries) as $osm |
        $windows[0] | map(
            . as $w |
            $wsm[($w.workspace_id | tostring)] as $wsrec |
            $osm[$wsrec.output] as $orec |
            {
                output: $wsrec.output,
                workspace: ($wsrec.name // "??"),
                app_id: ($w.app_id // "unknown"),
                w: (($w.layout.window_size[0] / $orec.logical.width) * 100 | round / 100),
                h: (($w.layout.window_size[1] / $orec.logical.height) * 100 | round / 100),
            }
        ) | sort'
}

build_expected >"$EXPECTED_JSON"

echo "harness: asserting restored windows match the snapshot"
# Restored windows start at winit's default surface size and are reconfigured
# to their tile by the compositor on a later frame, so poll until the live
# windows settle on the snapshot sizes instead of asserting a single instant.
deadline=$((SECONDS + BOOT_TIMEOUT))
while :; do
    nmsg windows >"$ACTUAL_JSON"
    nmsg workspaces >"$STAGE_DIR/workspaces.json"
    nmsg outputs >"$STAGE_DIR/outputs.json"
    build_actual >"$STAGE_DIR/actual-normalized.json"
    if diff -q \
        <(jq -S . "$EXPECTED_JSON") \
        <(jq -S . "$STAGE_DIR/actual-normalized.json") \
        >/dev/null; then
        break
    fi
    if ((SECONDS > deadline)); then
        echo "expected:" >&2
        jq . "$EXPECTED_JSON" >&2
        echo "actual:" >&2
        jq . "$STAGE_DIR/actual-normalized.json" >&2
        fail "restored windows do not match the snapshot"
    fi
    sleep 0.2
done

# Apply a preset that creates a workspace and launches each window separately.

echo "harness: applying fixture-preset"
nirivana apply fixture-preset >"$STAGE_DIR/apply.log" 2>&1 ||
    { cat "$STAGE_DIR/apply.log" >&2; fail "apply reported failure"; }
wait_for_window_count $((WINDOW_COUNT + 2))

preset_id="$(nmsg workspaces | jq -r '.[] | select(.name == "preset") | .id')"
[[ -n "$preset_id" ]] || fail "preset workspace was not created"
preset_windows="$(nmsg windows |
    jq --arg id "$preset_id" '[.[] | select((.workspace_id | tostring) == $id)] | length')"
[[ "$preset_windows" == 2 ]] ||
    fail "expected 2 windows on the preset workspace, got $preset_windows"
focused_name="$(nmsg workspaces | jq -r '.[] | select(.is_focused) | .name // ""')"
[[ "$focused_name" == "preset" ]] ||
    fail "preset workspace was not focused. Focused workspace: '$focused_name'"

echo "harness: PASS"