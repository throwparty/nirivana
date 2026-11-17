# NixOS VM test for the nirivana modules (FR-008).
#
# Nodes:
#   machine - restoreOnStartup = false: daemon unit active, config carries the
#             module's values, full harness cycle (AC-001, AC-002, AC-005)
#   restore - restoreOnStartup = true: restore unit skipped without a snapshot,
#             runs with one (AC-004, EC-001)
#   hm       - Home Manager delivery: daemon starts from the user context and
#             writes a snapshot (AC-003)
#
# Each node boots host niri on the virtual display (virtio-gpu via
# hardware.graphics.enable) from alice's autologin tty1 login session, then
# starts the module's units and drives the adapted T-015 harness against a
# nested niri session. The daemon only writes a snapshot when the session model
# changes (no write on a static session), so the machine node spawns a fixture
# window before asserting the snapshot file appears.
{
  pkgs,
  nirivana,
  fixture,
  nixosModule,
  homeManagerModule,
  homeManagerNixosModule,
}:
let
  # The harness and its nested niri config, bundled without the fixture crate
  # (the VM uses the Nix-built fixture via FIXTURE_BIN).
  harness = pkgs.runCommand "nirivana-harness" { } ''
    mkdir -p $out
    cp ${../integration/harness.sh} $out/harness.sh
    cp ${../integration/nested-config.kdl} $out/nested-config.kdl
    chmod +x $out/harness.sh
  '';

  # Shared node base: test user with DRM access, auto-login into a logind seat,
  # host niri started from the tty1 login, and the harness's tools.
  common =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    {
      users.users.alice = {
        isNormalUser = true;
        # DRM access for host niri on the virtio-gpu device.
        extraGroups = [ "video" ];
      };

      # Auto-login alice on tty1 so host niri runs inside a real logind seat;
      # libseat needs one to open the DRM device on the virtio GPU.
      services.getty.autologinUser = "alice";

      # Start host niri from alice's tty1 login. --session strips DISPLAY /
      # WAYLAND_DISPLAY from the environment (test-instrumentation exports
      # DISPLAY=:0.0, which would otherwise select the X11 backend) and picks
      # the DRM/TTY backend.
      programs.bash.loginShellInit = ''
        if [ "$(tty)" = "/dev/tty1" ]; then
          exec niri --session >/tmp/host-niri.log 2>&1
        fi
      '';

      environment.systemPackages = [
        pkgs.niri
        pkgs.jq
        pkgs.iproute2
        pkgs.binutils
        fixture
      ];

      # virtio-gpu (VirGL) so host niri can use the DRM backend; the default -vga
      # std device exposes no /dev/dri node.
      hardware.graphics.enable = true;
      virtualisation.qemu.options = [ "-vga none -device virtio-gpu-pci" ];
    };
in
pkgs.testers.runNixOSTest {
  name = "nirivana-vm-test";

  nodes.machine =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    {
      imports = [
        common
        nixosModule
      ];

      services.nirivana = {
        enable = true;
        snapshotIntervalSecs = 1;
        restoreOnStartup = false;
        applications = {
          "com.test.nirivana-fixture" = {
            command = [
              "${fixture}/bin/nirivana-fixture"
              "--count"
              "3"
              "--app-id"
              "com.test.nirivana-fixture"
            ];
          };
        };
      };
    };

  nodes.restore =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    {
      imports = [
        common
        nixosModule
      ];

      services.nirivana = {
        enable = true;
        snapshotIntervalSecs = 1;
        restoreOnStartup = true;
        applications = {
          "com.test.nirivana-fixture" = {
            command = [
              "${fixture}/bin/nirivana-fixture"
              "--count"
              "3"
              "--app-id"
              "com.test.nirivana-fixture"
            ];
          };
        };
      };
    };

  nodes.hm =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    {
      # Home Manager delivery for alice (EC-002: the modules are mutually
      # exclusive, so this node does not import nixosModule).
      imports = [
        common
        homeManagerNixosModule
      ];

      home-manager = {
        useGlobalPkgs = true;
        users.alice = {
          imports = [ homeManagerModule ];
          home.stateVersion = "25.11";
          services.nirivana = {
            enable = true;
            snapshotIntervalSecs = 1;
            restoreOnStartup = false;
            applications = {
              "com.test.nirivana-fixture" = {
                command = [
                  "${fixture}/bin/nirivana-fixture"
                  "--count"
                  "3"
                  "--app-id"
                  "com.test.nirivana-fixture"
                ];
              };
            };
          };
        };
      };
    };

  testScript = ''
    import re
    import time

    def wait_for_log(node, pattern, timeout=60):
        deadline = time.time() + timeout
        while time.time() < deadline:
            status, _ = node.execute(f"grep -q '{pattern}' /tmp/host-niri.log")
            if status == 0:
                return
            time.sleep(1)
        # EC-004: fail with the compositor log rather than hanging.
        node.succeed("cat /tmp/host-niri.log >&2")
        raise Exception(f"timed out waiting for '{pattern}' in host niri log")

    def alice_cmd(cmd):
        return (
            "su - alice -c 'export XDG_RUNTIME_DIR=/run/user/1000; "
            "export DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus; "
            f"{cmd}'"
        )

    def alice(node, cmd):
        return node.succeed(alice_cmd(cmd))

    def start_session(node):
        # Host niri is started by alice's autologin tty1 login shell
        # (services.getty.autologinUser + programs.bash.loginShellInit); wait
        # for it to come up, then wire its sockets into the user manager.
        node.wait_for_unit("multi-user.target")
        node.succeed("systemctl start user@1000.service")
        node.wait_for_unit("user@1000.service")
        wait_for_log(node, "listening on Wayland socket")
        wait_for_log(node, "IPC listening on")
        host_wl = node.succeed(
            "sed -n 's/.*listening on Wayland socket: \\([^ ]*\\).*/\\1/p' /tmp/host-niri.log | tail -1"
        ).strip()
        host_ipc = node.succeed(
            "sed -n 's/.*IPC listening on: \\([^ ]*\\).*/\\1/p' /tmp/host-niri.log | tail -1"
        ).strip()
        # Mirrors niri's systemd integration (EC-003): NIRI_SOCKET must reach
        # the user manager so the daemon unit can connect to the compositor.
        alice(
            node,
            f"NIRI_SOCKET={host_ipc} WAYLAND_DISPLAY={host_wl} "
            "systemctl --user import-environment NIRI_SOCKET WAYLAND_DISPLAY",
        )
        # Start the daemon unit directly. graphical-session.target ships with
        # RefuseManualStart=yes (only niri-session activates it, via
        # niri.service's BindsTo), so the test drives the unit on its own.
        alice(node, "systemctl --user start nirivana.service")
        return host_wl, host_ipc

    start_all()

    # --- machine node: full cycle (AC-001, AC-002, AC-005) ----------------
    host_wl, host_ipc = start_session(machine)

    # AC-001: the daemon unit is active.
    machine.wait_until_succeeds(alice_cmd("systemctl --user is-active nirivana.service"))

    # AC-002: the generated config carries the module's values.
    exec_start = alice(machine, "systemctl --user show nirivana.service -p ExecStart --value")
    m = re.search(r"--config (\S+)", exec_start)
    assert m is not None, f"no --config in ExecStart: {exec_start}"
    config_path = m.group(1)
    machine.succeed(f"grep -q 'snapshot_interval_secs = 1' {config_path}")
    machine.succeed(f"grep -q 'restore_timeout_secs = 30' {config_path}")
    machine.succeed(f"grep -q 'com.test.nirivana-fixture' {config_path}")

    # AC-001: the daemon writes a snapshot once the model changes.
    machine.succeed(
        f"su - alice -c 'NIRI_SOCKET={host_ipc} niri msg action spawn -- "
        "${fixture}/bin/nirivana-fixture --count 1 --app-id com.test.nirivana-fixture'"
    )
    machine.wait_until_succeeds("test -s /home/alice/.local/share/nirivana/session.json")

    # AC-005: the full snapshot, close-windows, restore cycle.
    machine.succeed(
        "su - alice -c 'export XDG_RUNTIME_DIR=/run/user/1000; "
        f"export WAYLAND_DISPLAY={host_wl}; "
        "export NIRIVANA_BIN=${nirivana}/bin/nirivana; "
        "export FIXTURE_BIN=${fixture}/bin/nirivana-fixture; "
        "${harness}/harness.sh'"
    )

    # --- restore node: restore-on-startup (AC-004, EC-001) ----------------
    host_wl, host_ipc = start_session(restore)

    # EC-001: no snapshot on first boot, so the restore unit is skipped. Start
    # it explicitly and let systemd evaluate its ConditionPathExists.
    alice(restore, "systemctl --user start nirivana-restore.service")
    restore.wait_until_succeeds(
        alice_cmd(
            "systemctl --user show nirivana-restore.service -p ConditionResult --value | grep -q no"
        )
    )

    # Seed a minimal valid snapshot (empty session document).
    restore.succeed("mkdir -p /home/alice/.local/share/nirivana")
    restore.succeed(
        "cat > /home/alice/.local/share/nirivana/session.json <<'EOF'\n"
        '{"version": 1, "outputs": {}, "workspaces": {}, "applications": [], "windows": {}}\n'
        "EOF"
    )

    # Restart the restore unit: the condition now holds, so it must run and
    # exit cleanly.
    alice(restore, "systemctl --user restart nirivana-restore.service")
    restore.wait_until_succeeds(
        alice_cmd(
            "systemctl --user show nirivana-restore.service -p ConditionResult --value | grep -q yes"
        )
    )
    restore.wait_until_succeeds(
        alice_cmd(
            "systemctl --user show nirivana-restore.service -p Result --value | grep -q success"
        )
    )

    # --- hm node: home-manager delivery (AC-003) --------------------------
    host_wl, host_ipc = start_session(hm)

    # AC-003: the daemon unit starts from the user context.
    hm.wait_until_succeeds(alice_cmd("systemctl --user is-active nirivana.service"))

    # AC-003: the daemon writes a snapshot once the model changes.
    hm.succeed(
        f"su - alice -c 'NIRI_SOCKET={host_ipc} niri msg action spawn -- "
        "${fixture}/bin/nirivana-fixture --count 1 --app-id com.test.nirivana-fixture'"
    )
    hm.wait_until_succeeds("test -s /home/alice/.local/share/nirivana/session.json")
  '';
}
