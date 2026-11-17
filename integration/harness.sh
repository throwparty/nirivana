#!/usr/bin/env bash
# T-015 Nested niri integration harness.
#
# Boots a real nested niri session as a winit window inside the current niri
# session, seeds a deterministic multi-window fixture application
# (integration/fixture, built here), and drives the full
# snapshot -> close-windows -> restore cycle against it. Asserts, via
# `niri msg` JSON against the nested session, that:
#
#   * restored windows match the snapshot by output, workspace, application,
#     and size (as a proportion of the working area) -- AC-002/AC-003,
#   * the focused workspace never changes during restore -- AC-004.
#
# Exits non-zero on any mismatch. A leftover wayland socket from a crashed run is
# warned about and removed; a live one means another run is in progress, which
# fails unless --force is passed. The nested niri config is
# integration/nested-config.kdl; a restore config with a per-app_id command
# override lives in the staging dir so restore respawns the fixture with the
# same window count the snapshot recorded.

set -euo pipefail

# --- Resolve paths -----------------------------------------------------------

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
CONFIG="$SCRIPT_DIR/nested-config.kdl"
FIXTURE_MANIFEST="$SCRIPT_DIR/fixture/Cargo.toml"
# Whether the caller supplied prebuilt binaries (VM test, CI). The defaults
# below don't count as "provided": a local run with no env vars must still
# build with cargo, exactly as before.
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
        *) fail "unknown argument: $arg (expected --force)" ;;
    esac
done

fail() {
    echo "harness: FAIL: $*" >&2
    exit 1
}

# Whether a Unix socket path currently has a live listener. `ss -xlH` lists only
# sockets that are actively listening; a leftover socket file appears in the
# directory but not in its output. The path is matched exactly (anchored by
# whitespace) so wayland-2 does not collide with wayland-20.
socket_alive() {
    local path="$1"
    ss -xlH 2>/dev/null | grep -q " ${path} "
}

# Guard against leftover or concurrent runs. The nested session binds the lowest
# free wayland-N; the host session (the compositor this harness runs inside)
# already owns one, and any other live wayland-N socket means another nested
# niri is running right now. A stale socket file with no listener is left from a
# crashed previous run and just silently bumps every new run to a higher number.
HOST_WL="${WAYLAND_DISPLAY:-}"
for n in $(seq 1 32); do
    sock="$RUNTIME_DIR/wayland-$n"
    [[ -e "$sock" ]] || continue
    [[ "$sock" == "$RUNTIME_DIR/$HOST_WL" ]] && continue
    if socket_alive "$sock"; then
        if (( FORCE )); then
            echo "harness: WARNING: $sock is active; --force given, continuing"
        else
            fail "$sock is active; a test run appears to be in progress (pass --force to override)"
        fi
    else
        echo "harness: WARNING: $sock is stale from a previous run; removing it"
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

# --- Build the fixture and nirivana ------------------------------------------

echo "harness: building fixture"
if [[ -n "$FIXTURE_BIN_PROVIDED" && -x "$FIXTURE_BIN" ]]; then
    echo "harness: using prebuilt fixture binary at $FIXTURE_BIN (skipping cargo build)"
else
    cargo build --manifest-path "$FIXTURE_MANIFEST" >/dev/null
fi

if [[ ! -x "$FIXTURE_BIN" ]]; then
    fail "fixture binary not found at $FIXTURE_BIN"
fi
if [[ -n "$NIRIVANA_BIN_PROVIDED" && -x "$NIRIVANA_BIN" ]]; then
    echo "harness: using prebuilt nirivana binary at $NIRIVANA_BIN (skipping cargo build)"
else
    cargo build --manifest-path "$ROOT_DIR/Cargo.toml" -p nirivana >/dev/null
fi
if [[ ! -x "$NIRIVANA_BIN" ]]; then
    fail "nirivana binary not found at $NIRIVANA_BIN"
fi

# Restore config: route the fixture's app_id to a command that opens exactly
# the recorded number of windows. restore spawns once (policy "single") and
# matches windows by process identity or app_id; without this override a
# multi-window instance would be respawned with its inferred command only.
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

# --- Boot nested niri as a winit window --------------------------------------

# Cargo-built binaries (the fixture) carry no RUNPATH, so on NixOS their dlopen
# of libwayland-client and libxkbcommon fails (winit NoWaylandLib/XKBNotFound).
# The nested niri binary finds both through its own RUNPATH; export just those
# dirs (not the whole runpath, which carries niri's glibc and would crash the
# fixture) so children spawned via `niri msg action spawn` inherit them (seed
# and restore respawn).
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

# The nested session picks its own sockets (wayland-2, wayland-3, ...) and IPC
# path automatically; parse them from its log. niri logs both on startup.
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

# --- Helpers that target the nested session ----------------------------------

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
            fail "timed out waiting for $expected window(s), have $count"
        fi
        sleep 0.2
    done
}

# --- Seed the fixture: one launch, N windows (AC-003) ------------------------

echo "harness: seeding $FIXTURE_APP_ID ($WINDOW_COUNT windows, single launch)"
nmsg action spawn -- "$FIXTURE_BIN" --count "$WINDOW_COUNT" --app-id "$FIXTURE_APP_ID" >/dev/null

wait_for_window_count "$WINDOW_COUNT"

# Put each fixture window on its own named workspace so the round trip can be
# asserted per-workspace. Windows are moved by id with focus: false; workspaces
# are indexed 1..N (niri is 1-based).
i=1
for wid in $(nmsg windows | jq -r '.[].id' | sort -n); do
    nmsg action move-window-to-workspace "$i" --window-id "$wid" --focus false >/dev/null
    nmsg action set-workspace-name "ws$i" --workspace "$i" >/dev/null
    i=$((i + 1))
done

# Focus workspace 1 so we can assert it never changes during restore.
nmsg action focus-workspace 1 >/dev/null
sleep 0.5

# --- Snapshot the seeded session ---------------------------------------------

echo "harness: snapshotting nested session"
nirivana snapshot --output "$SNAPSHOT" >/dev/null
[[ -s "$SNAPSHOT" ]] || fail "snapshot not written"

# --- Close everything, then restore ------------------------------------------

echo "harness: close-windows (destructive)"
nirivana test close-windows >/dev/null

focused_before="$(nmsg workspaces | jq -r '.[] | select(.is_focused) | .idx')"

echo "harness: restoring from snapshot"
nirivana restore --input "$SNAPSHOT" >"$STAGE_DIR/restore.log" 2>&1 ||
    { cat "$STAGE_DIR/restore.log" >&2; fail "restore reported failure"; }

focused_after="$(nmsg workspaces | jq -r '.[] | select(.is_focused) | .idx')"
echo "harness: focused workspace before=$focused_before after=$focused_after"
[[ "$focused_before" == "$focused_after" ]] || fail "focused workspace changed during restore"

wait_for_window_count "$WINDOW_COUNT"

# --- Assert restored windows match the snapshot ------------------------------

nmsg windows >"$ACTUAL_JSON"
nmsg workspaces >"$STAGE_DIR/workspaces.json"
nmsg outputs >"$STAGE_DIR/outputs.json"

# Expected set from the snapshot document: for every recorded window, its
# (output, workspace name, app_id, width/height as a fraction of the output
# logical size). Actual set from the live session, normalized the same way.
# Live windows carry no workspace name; join via workspaces by workspace id.
# Compare as sorted multisets.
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
        echo "--- expected ---" >&2
        jq . "$EXPECTED_JSON" >&2
        echo "--- actual ---" >&2
        jq . "$STAGE_DIR/actual-normalized.json" >&2
        fail "restored windows do not match the snapshot"
    fi
    sleep 0.2
done

# --- Apply a preset: new workspace, one launch per window --------------------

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
    fail "preset workspace was not focused (got '$focused_name')"

echo "harness: PASS"