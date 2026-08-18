# NixOS and Home Manager modules

**Status:** implemented  **Created:** 2026-08-18  **Author:** Luke Carrier

Nirivana is a Rust daemon that runs alongside the Niri window manager and provides session management (snapshot, close-windows, restore); the foundations ADR (2026-08-15) specified and largely implemented its capture/restore core. This ADR packages nirivana for NixOS users: two thin modules, one for NixOS and one for Home Manager, that configure the same thing — a systemd user service unit that starts the daemon. The NixOS module does so from the system context, the Home Manager module from the user context; you use one or the other.

Key decisions were reached through the align process. The modules live in this repo's flake (nixosModules.default and homeManagerModules.default). The modules expose a full config surface and generate the daemon's config.toml. The daemon and restore subcommands gain a --config path argument, because they currently read only $XDG_CONFIG_HOME/nirivana/config.toml; the NixOS module can then deliver store-immutable config to the service. NIRI_SOCKET is inherited from the session environment niri imports into the systemd user manager at startup, so the unit needs no hardcoded socket path. Restore-on-startup is a separate one-shot unit defaulting to on. The VM test reuses the T-015 nested-niri integration harness, adapted to Nix-built binaries, and runs locally with CI deferred.

Out of scope: fixing the repo's stale flake, which is a verbatim copy of the compass flake and builds pname compass rather than nirivana. The user fixes this before implementation.


## Problem

Nirivana has no first-class NixOS or Home Manager packaging: the repo's flake is a stale copy that builds a different project (compass), and running the daemon today requires hand-writing a systemd user service unit and a config file.

## Goals

- Two thin modules, NixOS and Home Manager, that expose the same options and configure the same thing: a systemd user service unit that starts the daemon
- Full config surface: the modules generate the daemon's config.toml, with the NixOS module delivering it via a daemon config-path override
- Restore-on-startup via a separate one-shot unit, defaulting to on and tolerating a missing snapshot
- A NixOS VM test reusing the T-015 nested-niri harness, run locally, that exercises the full snapshot, close-windows, restore cycle against the packaged modules

## Non-goals

- Fixing the stale flake, which currently builds compass rather than nirivana (done by the user before implementation)
- CI automation for the VM test
- Managing niri configuration, key bindings, or startup spawns from the modules
- Publishing the modules to the throwparty/nix repository


## Functional Requirements

### FR-001: NixOS module

The flake exports nixosModules.default: an enable option that, when set, defines a systemd user service unit starting the nirivana daemon from the system context.

**Slug:** `nixos-module`

### FR-002: Home Manager module

The flake exports homeManagerModules.default: the same option surface as the NixOS module, defining the service unit from the user context.

**Slug:** `home-manager-module`

### FR-003: Shared option surface

Both modules expose the same options: enable, package, snapshotIntervalSecs, restoreTimeoutSecs, an applications map of app_id to launch command overrides, and restoreOnStartup. The option definitions are shared between the modules so they cannot drift.

**Slug:** `shared-option-surface`

### FR-004: Config generation

The modules render the daemon configuration (snapshot interval, restore timeout, app overrides) to TOML and deliver it as the config file the service unit passes to the daemon.

**Slug:** `config-generation`

### FR-005: Config path override

The daemon and restore subcommands accept a --config <path> argument that overrides the default config path ($XDG_CONFIG_HOME/nirivana/config.toml). The NixOS module writes the generated config to the store and passes --config in both service units; the Home Manager module writes the generated config to the user's XDG config home.

**Slug:** `config-path-override`

### FR-006: Session-bound service unit

The service unit binds to the graphical session: PartOf=graphical-session.target, After=graphical-session.target, WantedBy=graphical-session.target, with Restart=on-failure. NIRI_SOCKET is inherited from the session environment niri imports into the systemd user manager.

**Slug:** `session-bound-service-unit`

### FR-007: Restore-on-startup hook

A separate one-shot unit (nirivana-restore.service, Type=oneshot, After= the daemon unit, WantedBy=graphical-session.target) runs nirivana restore at session start, gated by the restoreOnStartup option (default on). It tolerates a missing snapshot (first boot) by exiting cleanly.

**Slug:** `restore-on-startup-hook`

### FR-008: NixOS VM test

A NixOS VM test reuses the T-015 integration harness: host niri runs as the VM's session compositor on the virtual display, nested niri as a winit window inside it, driving the full snapshot, close-windows, restore cycle against the module-managed service. The harness uses Nix-built binaries rather than cargo-built ones. Exposed as a flake check, run locally.

**Slug:** `vm-test`

## Non-functional Requirements

### NFR-001: Single source of truth

The NixOS and Home Manager modules share one option definition; a change to the option surface in one must appear in the other.

**Slug:** `single-source-of-truth`

### NFR-002: Purity

Module activation writes only through Nix: the NixOS module delivers config from the store and the Home Manager module through home-manager's file management; there are no activation-time writes into the user's home from the system context.

**Slug:** `purity`

### NFR-003: Idempotent activation

Reapplying or rebuilding the module configuration leaves the service unit and config file unchanged in effect.

**Slug:** `idempotent-activation`

### NFR-004: Testability

The VM test asserts the full cycle via niri msg --json using the same normalized window matching as the T-015 harness, and runs with a single local nix command.

**Slug:** `testability`

## Acceptance Criteria

### AC-001: NixOS module runs the daemon

With the NixOS module enabled, the VM's systemd user service starts the daemon, which connects to niri and writes a snapshot.

**Slug:** `nixos-module-runs-daemon`

### AC-002: Config surface honoured

Setting snapshotIntervalSecs and applications in the module yields a service whose daemon uses those values, verified via the generated config and daemon behaviour.

**Slug:** `config-surface-honoured`

### AC-003: Home Manager module runs the daemon

A Home Manager configuration with the module enabled starts the daemon from the user context.

**Slug:** `hm-module-runs-daemon`

### AC-004: Restore-on-startup

With restoreOnStartup enabled and a prior snapshot present, session start runs restore; with no snapshot, it exits cleanly without error.

**Slug:** `restore-on-startup-ac`

### AC-005: Full cycle in VM

The VM test's snapshot, close-windows, restore cycle passes: restored windows match the snapshot by output, workspace, application, and size, and the focused workspace never changes during restore.

**Slug:** `full-cycle-in-vm`

## Edge Cases

### EC-001: Missing snapshot at first boot

The restore one-shot unit exits cleanly when no snapshot exists yet, so a fresh install never fails the session.

**Slug:** `missing-snapshot-first-boot`
### EC-002: Both modules enabled

Enabling both modules simultaneously defines the service unit twice; the modules are documented as mutually exclusive, and systemd surfaces the duplicate unit as a configuration error.

**Slug:** `both-modules-enabled`
### EC-003: Session environment not imported

If niri's systemd integration is not in use, NIRI_SOCKET may be unset in the service environment; the daemon fails fast with its existing error; the module documentation states the requirement.

**Slug:** `session-environment-not-imported`
### EC-004: VM display backend unavailable

The VM test requires a working virtual display for host niri; if the backend cannot start, the test fails with a clear diagnostic rather than a hang.

**Slug:** `vm-display-unavailable`

