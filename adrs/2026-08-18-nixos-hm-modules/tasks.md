# NixOS and Home Manager modules — Tasks

## Tasks

### [x] T-001: Config path argument

Add a --config <path> argument to the daemon and restore subcommands in crates/nirivana/src/main.rs. Both currently load config via nirivana_config::load(nirivana_config::default_path()); the argument overrides the path. No other subcommand loads config.


| Field | Value |
|-------|-------|
| Success Criteria | cargo test is green; nirivana daemon --config <path> and nirivana restore --config <path> load the given file (verified by pointing at a config with a distinctive snapshot_interval_secs and observing behaviour, or a unit test); default behaviour is unchanged when the flag is absent. |
| Complexity | 🟢 Low |
| Effort | 1h |
| Depends On |  |
| References | config-path-override |

### [x] T-002: Shared module options

Create nix/modules/nirivana.nix with the shared option surface: options.services.nirivana.{enable, package, snapshotIntervalSecs (default 300), restoreTimeoutSecs (default 30), applications (attrsOf str), restoreOnStartup (default true)}. Render the daemon config to TOML via pkgs.formats.toml, matching the daemon's config schema (snapshot_interval_secs, restore_timeout_secs, [applications]).


| Field | Value |
|-------|-------|
| Success Criteria | The module evaluates; option types and defaults are correct; the generated TOML parses with the daemon's config loader and carries the option values. |
| Complexity | 🟡 Medium |
| Effort | 2-3h |
| Depends On |  |
| References | shared-option-surface,config-generation,single-source-of-truth |

### [x] T-003: Service units

In nix/modules/nirivana.nix, emit the systemd user units once, in NixOS-canonical form (wantedBy/unitConfig/serviceConfig), under the internal `units` option: nirivana (Type=simple, PartOf/After/WantedBy graphical-session.target, Restart=on-failure, ExecStart nirivana daemon) and nirivana-restore (Type=oneshot, After graphical-session.target and nirivana.service, ConditionPathExists=%h/.local/share/nirivana/session.json, gated by restoreOnStartup, ExecStart nirivana restore). NixOS and Home Manager's systemd options use different shapes, so the shared module cannot emit either form directly; the wrappers (T-004) map the canonical units into each context's systemd.user.services. Document that the modules are mutually exclusive and that niri's systemd integration must import NIRI_SOCKET.


| Field | Value |
|-------|-------|
| Success Criteria | The canonical units carry the right Type, ExecStart, ordering, and conditions; the restore unit is absent when restoreOnStartup is false; the documentation notes EC-002 and EC-003. |
| Complexity | 🟡 Medium |
| Effort | 2-3h |
| Depends On | T-002 |
| References | nixos-module,home-manager-module,session-bound-service-unit,restore-on-startup-hook,purity,idempotent-activation,missing-snapshot-first-boot,both-modules-enabled,session-environment-not-imported |

### [x] T-004: Flake wrappers

In nix/flake.nix, export nixosModules.default and homeManagerModules.default: each imports the shared module, defaults services.nirivana.package to self.packages.${pkgs.system}.default, and maps the shared units into its delivery context — nixos maps systemd.user.services directly, installs the package via environment.systemPackages, and passes --config <store path> in ExecStart; home translates the units to the capitalized [Unit]/[Service]/[Install] sections, installs via home.packages, and writes the config to xdg.configFile at the default path.


| Field | Value |
|-------|-------|
| Success Criteria | nix flake show lists both modules; a minimal consumer configuration (NixOS and Home Manager) evaluates with the package default applied. |
| Complexity | 🟢 Low |
| Effort | 1h |
| Depends On | T-003 |
| References | nixos-module,home-manager-module |

### [x] T-005: Harness build-skip

Adapt integration/harness.sh to skip the fixture and nirivana cargo builds when FIXTURE_BIN and NIRIVANA_BIN are set and executable, so the VM test can pass Nix-built binaries without a cargo toolchain. The existing local workflow (no env vars) must keep building with cargo.


| Field | Value |
|-------|-------|
| Success Criteria | With FIXTURE_BIN and NIRIVANA_BIN set, the harness runs without invoking cargo; without them, the existing cargo build behaviour is unchanged. |
| Complexity | 🟢 Low |
| Effort | 1h |
| Depends On |  |
| References | vm-test |

### [x] T-006: Fixture package

Add a Nix derivation building integration/fixture with the flake's rust toolchain (buildRustPackage over the fixture crate, using its Cargo.lock).


| Field | Value |
|-------|-------|
| Success Criteria | nix build produces a runnable nirivana-fixture binary; the binary opens the expected number of windows with the given app_id. |
| Complexity | 🟢 Low |
| Effort | 1-2h |
| Depends On |  |
| References | vm-test |

### [x] T-007: VM test machine node

Add nix/vm-test.nix: a runNixOSTest machine node importing the NixOS module with snapshotIntervalSecs = 1, an applications override routing the fixture app_id to the Nix-built fixture binary, and restoreOnStartup = false. Enable a virtio-gpu (DRM) and hardware.graphics; install niri, jq, iproute2, binutils, and the fixture. The test script starts host niri on the virtual display, waits for its Wayland socket, asserts the module's daemon unit is active and writes a snapshot, then runs the adapted harness (NIRIVANA_BIN and FIXTURE_BIN set, nested config bundled) and asserts the full snapshot, close-windows, restore cycle passes. Wire it as checks.${system}.vm-test in the flake.


| Field | Value |
|-------|-------|
| Success Criteria | nix build .#checks.<system>.vm-test passes: the daemon unit is active and a snapshot appears (AC-001), the generated config carries the module's values (AC-002), and the harness round trip matches by output, workspace, application, and size with focus preserved (AC-005). |
| Complexity | 🔴 High |
| Effort | 5-7h |
| Depends On | T-004,T-005,T-006 |
| References | vm-test,nixos-module-runs-daemon,config-surface-honoured,full-cycle-in-vm,testability,vm-display-unavailable |

### [x] T-008: VM test restore node

Add a second node to nix/vm-test.nix with restoreOnStartup = true: on first session start with no snapshot, assert the restore unit is skipped (ConditionPathExists); then seed a minimal valid snapshot at ~/.local/share/nirivana/session.json, restart the session, and assert the restore unit ran and exited successfully.


| Field | Value |
|-------|-------|
| Success Criteria | nix build .#checks.<system>.vm-test passes the restore node: the unit is skipped without a snapshot and runs with one (AC-004, EC-001). |
| Complexity | 🟡 Medium |
| Effort | 2-3h |
| Depends On | T-007 |
| References | restore-on-startup-ac,missing-snapshot-first-boot |

### [x] T-009: VM test HM node

Add a third node to nix/vm-test.nix that enables the Home Manager module via home-manager.nixosModules.home-manager for the test user, with restoreOnStartup = false. Start host niri and assert the daemon unit starts from the user context and writes a snapshot.


| Field | Value |
|-------|-------|
| Success Criteria | nix build .#checks.<system>.vm-test passes the HM node: the daemon starts from the user context and writes a snapshot (AC-003). |
| Complexity | 🟡 Medium |
| Effort | 2-3h |
| Depends On | T-007 |
| References | hm-module-runs-daemon |

