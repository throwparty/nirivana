# NixOS and Home Manager modules — Implementation Plan

## Approach

Extend the daemon with a --config path argument on the daemon and restore subcommands (the only config consumers), defaulting to the existing $XDG_CONFIG_HOME/nirivana/config.toml path. Then add a shared Nix module, nix/modules/nirivana.nix, parameterized by a delivery context (nixos or home): it defines the option surface (enable, package, snapshotIntervalSecs, restoreTimeoutSecs, applications, restoreOnStartup), renders the daemon config to TOML via pkgs.formats.toml, and emits two systemd user units — the daemon (simple, graphical-session-bound, Restart=on-failure) and a restore one-shot gated by restoreOnStartup with ConditionPathExists for first boot. The flake wraps the shared module as nixosModules.default and homeManagerModules.default, defaulting package to the flake's own package. A NixOS VM test (pkgs.testers.runNixOSTest) boots machines with the module enabled, starts host niri on the virtual display (virtio-vga-gl), and runs the adapted T-015 harness against a nested niri session to exercise the full snapshot, close-windows, restore cycle.

## Architecture

The module layer is one shared module body plus two thin flake wrappers. Both NixOS and Home Manager provide systemd.user.services, so the shared module emits the same units in both contexts; the delivery argument selects only how the package and config reach the user: nixos installs the package via environment.systemPackages and passes --config <store path> in ExecStart; home installs via home.packages and writes the config to xdg.configFile at the default path. The flake wrappers import the shared module and default services.nirivana.package to self.packages.${pkgs.system}.default, so consumers get a turnkey module.

The daemon change is minimal: clap gains --config on daemon and restore; the load call becomes args.config.unwrap_or_else(default_path).

The VM test layers the real deployment. The machine node imports the NixOS module with test values (snapshotIntervalSecs = 1, an applications override routing the fixture app_id to the Nix-built fixture binary, restoreOnStartup = false) and installs niri plus the harness's tools (jq, iproute2, binutils). The test script starts host niri on the virtual display, waits for its Wayland socket, asserts the module's daemon unit is active and has written a snapshot, then runs the adapted harness with NIRIVANA_BIN and FIXTURE_BIN set so no cargo toolchain is needed in the VM. The harness boots nested niri as a winit window inside host niri and drives the full cycle, asserting via niri msg --json. A second node verifies restore-on-startup: with no snapshot the unit is skipped; with a seeded snapshot it runs. A third node enables the Home Manager module via home-manager.nixosModules.home-manager and asserts the daemon starts from the user context (AC-003).


```mermaid
sequenceDiagram
    participant TS as test script (VM)
    participant HN as host niri (virtio-vga-gl)
    participant DV as nirivana daemon (module unit)
    participant NN as nested niri (winit window)
    participant FX as fixture app
    TS->>HN: start compositor on virtual display
    HN->>DV: activate graphical-session.target
    TS->>DV: assert active, snapshot written (AC-001/002)
    TS->>NN: run harness (winit window inside HN)
    NN->>FX: seed 3 windows
    TS->>NN: snapshot, close-windows, restore (harness)
    NN->>FX: respawn and place windows
    TS->>NN: assert round trip via niri msg --json (AC-005)
```

## Technologies

| Technology | Role |
|------------|------|
| NixOS module system | Option declarations and systemd.user.services units from the system context |
| Home Manager module system | The same option surface and units from the user context |
| pkgs.formats.toml | Renders module options to the daemon's config.toml |
| pkgs.testers.runNixOSTest | Boots the VM test machines and drives the harness |
| systemd | User units bound to graphical-session.target; ConditionPathExists for first-boot restore |
| clap | --config argument on the daemon and restore subcommands |
| virtio-vga-gl | 3D-accelerated virtual display for host niri in the VM test |

## Components

### nirivana-config

Daemon config path argument

clap gains --config on the daemon and restore subcommands; the config load call becomes args.config.unwrap_or_else(nirivana_config::default_path). No other subcommand loads config (FR-005).


### shared-module

One module body for both contexts

Defines options.services.nirivana (enable, package, snapshotIntervalSecs, restoreTimeoutSecs, applications, restoreOnStartup); renders config.toml via pkgs.formats.toml; emits systemd.user.services.nirivana (simple, PartOf/After/WantedBy graphical-session.target, Restart=on-failure) and nirivana-restore (oneshot, After graphical-session.target and nirivana.service, ConditionPathExists=%h/.local/share/nirivana/session.json, gated by restoreOnStartup). The delivery argument selects package installation (environment.systemPackages vs home.packages) and config delivery (store path plus --config vs xdg.configFile at the default path) (FR-001, FR-002, FR-003, FR-004, FR-006, FR-007, NFR-001, NFR-002, EC-001, EC-002).


### flake-wrappers

nixosModules.default and homeManagerModules.default

Each wrapper imports the shared module with its delivery context and defaults services.nirivana.package to self.packages.${pkgs.system}.default so the module is turnkey; checks.${system}.vm-test wires the VM test (FR-001, FR-002, FR-008).


### vm-test

NixOS VM test for the module

runNixOSTest with three nodes: machine (restoreOnStartup = false) asserts the daemon unit is active and writes a snapshot (AC-001), the generated config carries the module's values (AC-002), and the harness cycle passes (AC-005); restore (restoreOnStartup = true) asserts the restore unit is skipped without a snapshot and runs with one (AC-004); home-manager enables the HM module via home-manager.nixosModules.home-manager and asserts the daemon starts from the user context (AC-003). Enables virtio-vga-gl and hardware.graphics; installs niri, jq, iproute2, binutils, and the fixture package (FR-008, NFR-004, EC-004).


### harness-adaptation

Reuse the T-015 harness in the VM

The harness skips the fixture and nirivana cargo builds when FIXTURE_BIN and NIRIVANA_BIN are set and executable, so the VM test passes Nix-built binaries without a cargo toolchain. The nested config is bundled alongside the harness in the VM (FR-008).


### fixture-package

Nix-built fixture binary

buildRustPackage over integration/fixture using the flake's rust toolchain; the VM test routes the fixture app_id to it via the applications option (FR-008, AC-005).


## Data Flow

Config: the module renders options to TOML via pkgs.formats.toml — the nixos delivery writes it to the store and passes --config in both units' ExecStart; the home delivery writes it to ~/.config/nirivana/config.toml via xdg.configFile and relies on the default path. Session: at graphical-session start, nirivana.service starts the daemon (NIRI_SOCKET inherited from niri's imported session environment); nirivana-restore.service runs once after it, skipped by ConditionPathExists when no snapshot exists. VM test: the test script starts host niri on the virtual display, exports WAYLAND_DISPLAY, and runs the harness; the harness boots nested niri as a winit window, seeds the fixture, snapshots, closes windows, restores, and asserts the round trip via niri msg --json.


## Deployment

Consumers import the flake and enable one module: nixosModules.default for system-managed user services (package system-wide, config from the store via --config), homeManagerModules.default for user-managed services (package in the user profile, config at the default path). The modules are mutually exclusive (EC-002). The VM test runs locally via nix build .#checks.<system>.vm-test; CI is deferred.

