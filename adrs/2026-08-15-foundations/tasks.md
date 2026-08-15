# Nirivana Session Management — Tasks

## Tasks

### [x] T-001: Niri socket probe

Create the Rust crate and a minimal client that connects to $NIRI_SOCKET over UnixStream, sends a Request, and reads the JSON Reply. Define the local serde types for Request, Reply, Event, Window, Workspace, and Output (tolerating unknown fields and variants), and the IpcClient trait. Add a probe subcommand that prints windows, workspaces, and outputs as JSON.


| Field | Value |
|-------|-------|
| Success Criteria | nirivana probe windows matches niri msg --json windows against the live session; outputs and workspaces likewise. |
| Complexity | 🟢 Low |
| Effort | 1-2h |
| Depends On |  |
| References | snapshot-session-state,schema-versioning |

### [x] T-002: Event stream probe

Extend the client with an event stream reader: request EventStream and print each event as it arrives. Verify the documented semantics up front: full current state first, then incremental updates; watch for the documented race cases (e.g. a window referencing a removed workspace).


| Field | Value |
|-------|-------|
| Success Criteria | Running the probe in the live session prints a full-state snapshot on connect, then WindowOpenedOrChanged and related events as windows are opened, moved, and closed; observed behaviour matches the documented semantics. |
| Complexity | 🟢 Low |
| Effort | 1-2h |
| Depends On | T-001 |
| References | event-driven-model |

### [x] T-003: Mock IPC transport and test fixtures

Build the testing foundation: a scripted IpcClient implementation that replays recorded event sequences, captures issued actions, and can be asserted against; plus fixture factories for event scripts, window/workspace/output state, snapshot documents, and synthetic /proc trees. No live niri required.


| Field | Value |
|-------|-------|
| Success Criteria | cargo test runs green with no live niri dependency; fixtures can express the event sequences observed in T-002 and the state shapes from T-001. |
| Complexity | 🟡 Medium |
| Effort | 2-3h |
| Depends On | T-001 |
| References | testability |

### [x] T-004: Session model folding

Implement the pure in-memory model (outputs seeded at connect and on demand; workspaces keyed internally by stable id, exposed grouped by output name and per-output index; windows; pid groups) and fold(event). Unit tests use the mock's scripted sequences; a dev cross-check asserts the folded model equals a fresh request of windows, workspaces, and outputs on the live session.


| Field | Value |
|-------|-------|
| Success Criteria | cargo test is green using the mock; against the live session the folded model converges to the state returned by niri msg --json windows, workspaces, outputs. |
| Complexity | 🟡 Medium |
| Effort | 3-4h |
| Depends On | T-002,T-003 |
| References | snapshot-session-state,event-driven-model |

### [x] T-005: Launch inference against real apps

Group captured windows by pid into application instances and infer each launch command from /proc/<pid>/exe. Unit tests use synthetic /proc fixtures. Include a subcommand that prints the would-be inferred applications for the live session so results can be eyeballed against the user's real applications.


| Field | Value |
|-------|-------|
| Success Criteria | Inferred commands for the live session are runnable or overridable for every real application, and exceptions (e.g. interpreter wrappers) are visible and acknowledged; windows with pid None are excluded; cargo test covers /proc fixtures and missing entries. |
| Complexity | 🟡 Medium |
| Effort | 2-3h |
| Depends On | T-004 |
| References | launch-command-inference,unattributable-windows |

### [x] T-006: Snapshot document: capture milestone

Serialize the model plus inferred applications into the versioned JSON document {version, outputs, workspaces, applications, windows}; atomic write via temp file plus rename; load round-trips; wire the snapshot subcommand. Unit tests cover serialization and atomic write behaviour.


| Field | Value |
|-------|-------|
| Success Criteria | nirivana snapshot against the live session writes a document that loads back unchanged and matches the session; the resulting file is a usable, inspectable capture artifact; cargo test covers the write path. |
| Complexity | 🟡 Medium |
| Effort | 2-3h |
| Depends On | T-004,T-005 |
| References | snapshot-session-state,debounced-snapshot-writes,schema-versioning |

### [x] T-007: close-windows subcommand

Wire close-windows: request the open windows and issue Action::CloseWindow for each. Nested under the `test` subcommand and marked destructive in the CLI.


| Field | Value |
|-------|-------|
| Success Criteria | nirivana test close-windows empties the live session; niri msg windows reports no windows afterwards. |
| Complexity | 🟢 Low |
| Effort | 1h |
| Depends On | T-001 |
| References | cli-subcommands |

### [x] T-008: Single-application restore spike

Smallest demonstrable restore: spawn one application via Action::Spawn, watch the event stream for its window, move it to a target existing workspace with focus: false, and apply the recorded size as a proportion of the working area. Drive it from a hand-written fixture record rather than the full pipeline; unit test the decision logic against the mock. Nested under the `test` subcommand as `nirivana test restore`.


| Field | Value |
|-------|-------|
| Success Criteria | With a scratch fixture (e.g. a terminal), the spawned window lands on the target workspace sized proportionally as recorded (0..1 of the working area), and the focused workspace never changes during the run; cargo test covers the placement decisions. |
| Complexity | 🟡 Medium |
| Effort | 3-4h |
| Depends On | T-002,T-003 |
| References | restore-without-focus-stealing,focus-stability |

### T-009: Multi-window window matching

Extend the spike to match appearing windows to recorded placements FIFO by app_id, so a single launch (e.g. a terminal or browser with several windows) distributes its windows to their recorded workspaces in capture order. Unit test the matcher against scripted events.


| Field | Value |
|-------|-------|
| Success Criteria | A multi-window fixture restores with one launch, each window on its recorded workspace and in capture order; the focused workspace never changes; cargo test covers FIFO matching. |
| Complexity | 🟡 Medium |
| Effort | 3-4h |
| Depends On | T-008 |
| References | window-application-matching,multi-window-single-launch |

### [x] T-010: Workspace reconstruction

Build workspace reconstruction so it runs before any application is launched: given a snapshot whose (output, index) workspace layout does not match the current session, rename and reposition workspaces (SetWorkspaceName, MoveWorkspaceToIndex, MoveWorkspaceToMonitor) to recreate the recorded layout. Unit test the reconstruction plan against the mock.


| Field | Value |
|-------|-------|
| Success Criteria | After reconstruction, niri msg --json workspaces matches the snapshot's (output, index, name) layout; the focused workspace never changes; cargo test covers the reconstruction plan. |
| Complexity | 🟡 Medium |
| Effort | 3-4h |
| Depends On | T-003,T-006 |
| References | fresh-session-restore,focus-stability |

### [x] T-011: Restore pipeline: happy path

Wire the full restore, in order: reconstruct workspaces (T-010), then resolve each application's command, spawn each application once, match and place windows using the T-009 matcher, and report outcomes. Add the restore subcommand. Unit tests drive the pipeline against the mock; live validation reuses the snapshot from T-006 and the close-windows cycle from T-007.


| Field | Value |
|-------|-------|
| Success Criteria | snapshot, close-windows, restore against the live session reproduces the snapshot's windows by output, workspace, application, and size, with workspaces reconstructed before any application launches; pre-existing and unmatched windows are left untouched; cargo test runs the pipeline end to end on the mock. |
| Complexity | 🔴 High |
| Effort | 4-6h |
| Depends On | T-007,T-008,T-009,T-010 |
| References | restore-without-focus-stealing,window-application-matching,cli-subcommands,idempotent-restore,extra-windows,stale-snapshot,unmatched-windows-left-alone |

### [x] T-012: Config overrides and stale commands

Add the config file (TOML) with an [applications] map of app_id to launch command overrides, applied with precedence over inferred commands; skip applications whose resolved command no longer exists. Unit tests cover precedence and missing executables.


| Field | Value |
|-------|-------|
| Success Criteria | With an override configured, restore launches the overridden command rather than the inferred one; applications whose resolved executable is gone are skipped and reported; cargo test covers both. |
| Complexity | 🟡 Medium |
| Effort | 2-3h |
| Depends On | T-011 |
| References | launch-command-overrides,override-routing,stale-executable-paths |

### [x] T-013: Restore tolerance and edge cases

Add per-application placement timeouts that report and continue; handle shared app_id and single-instance applications by ordered assignment with reported shortfalls; skip workspaces on disconnected outputs; harden failure paths.


| Field | Value |
|-------|-------|
| Success Criteria | A launch that never yields its windows is abandoned and reported while the restore continues; shared-app_id and single-instance runs complete without aborting; cargo test covers each edge case. |
| Complexity | 🟡 Medium |
| Effort | 3-4h |
| Depends On | T-011 |
| References | restore-failure-tolerance,failed-launch,shared-app-id,single-instance-applications,missing-output |

### [x] T-014: Daemon capture loop

Wire the daemon: connect the event stream, fold events into the model, and write the snapshot at most once per interval (default 300s, configurable) and only when the model changed. Unit tests verify write cadence against the mock.


| Field | Value |
|-------|-------|
| Success Criteria | nirivana daemon writes at most one snapshot per interval and nothing while the session is static; cargo test covers the cadence logic against the mock. |
| Complexity | 🟡 Medium |
| Effort | 3-4h |
| Depends On | T-003,T-004,T-006 |
| References | event-driven-model,debounced-snapshot-writes,capture-efficiency,snapshot-write-cadence |

### T-015: Nested niri integration harness

Bash harness that boots a real nested niri session as a winit window, seeds fixture applications, and drives the full snapshot, close-windows, restore cycle, asserting the final state via niri msg --json.


| Field | Value |
|-------|-------|
| Success Criteria | The full cycle passes against the nested session: windows match by output, workspace, application, and size; the focused workspace never changes during restore; the harness exits non-zero on any mismatch. |
| Complexity | 🔴 High |
| Effort | 5-7h |
| Depends On | T-011,T-012,T-013,T-014 |
| References | testability,capture-round-trip,focus-preservation,fresh-session-restore |

