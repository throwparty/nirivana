# Test the nirivana modules in NixOS VMs. See FR-008.
#
# The machine node disables restoreOnStartup. It checks the daemon unit and
# generated config, then runs the full harness cycle. See AC-001, AC-002, and
# AC-005. The restore node enables restoreOnStartup and checks that systemd
# skips restore without a snapshot and runs it with one. See AC-004 and EC-001.
# The hm node checks that Home Manager starts the daemon in the user context
# and writes a snapshot. See AC-003.
#
# Each node boots host Niri on a virtio-gpu display through
# hardware.graphics.enable. Alice's autologin tty1 session starts Niri and the
# module units. The adapted T-015 harness then drives a nested Niri session.
# The daemon does not write an unchanged session model, so the machine node
# spawns a fixture window before expecting the snapshot file.
{
  pkgs,
  nirivana,
  fixture,
  nixosModule,
  homeManagerModule,
  homeManagerNixosModule,
}:
let
  # Bundle the harness and nested Niri config without the fixture crate. The VM
  # selects the Nix-built fixture through FIXTURE_BIN.
  harness = pkgs.runCommand "nirivana-harness" { } ''
    mkdir -p $out
    cp ${../integration/harness.sh} $out/harness.sh
    cp ${../integration/nested-config.kdl} $out/nested-config.kdl
    chmod +x $out/harness.sh
  '';

  # Give each node a test user with DRM access, a logind seat through
  # auto-login, host Niri on tty1, and the harness tools.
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

      # Auto-login alice on tty1 so host Niri runs inside a logind seat. Libseat
      # needs that seat to open the DRM device on the virtio GPU.
      services.getty.autologinUser = "alice";

      # Start host Niri from alice's tty1 login. Test instrumentation exports
      # DISPLAY=:0.0, which would otherwise select the X11 backend. The
      # --session flag removes DISPLAY and WAYLAND_DISPLAY from the environment
      # and selects the DRM/TTY backend.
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

      # Use virtio-gpu with VirGL so host Niri can use the DRM backend. The
      # default -vga std device exposes no /dev/dri node.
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
      # Test Home Manager delivery for alice without importing nixosModule.
      # The two modules are mutually exclusive. See EC-002.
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
        # Print the compositor log on timeout instead of hanging. See EC-004.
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
        # Alice's autologin tty1 shell starts host Niri through
        # services.getty.autologinUser and programs.bash.loginShellInit. Wait for
        # startup, then import its sockets into the user manager.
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
        # Copy Niri's systemd integration. NIRI_SOCKET must reach the user
        # manager so the daemon can connect to the compositor. See EC-003.
        alice(
            node,
            f"NIRI_SOCKET={host_ipc} WAYLAND_DISPLAY={host_wl} "
            "systemctl --user import-environment NIRI_SOCKET WAYLAND_DISPLAY",
        )
        # Start the daemon unit directly. graphical-session.target sets
        # RefuseManualStart=yes, and only niri-session activates it through
        # niri.service's BindsTo. The test therefore starts this unit on its own.
        alice(node, "systemctl --user start nirivana.service")
        return host_wl, host_ipc

    start_all()

    # Run the full cycle on the machine node. See AC-001, AC-002, and AC-005.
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

    # Run the full snapshot, close-windows, and restore cycle. See AC-005.
    machine.succeed(
        "su - alice -c 'export XDG_RUNTIME_DIR=/run/user/1000; "
        f"export WAYLAND_DISPLAY={host_wl}; "
        "export NIRIVANA_BIN=${nirivana}/bin/nirivana; "
        "export FIXTURE_BIN=${fixture}/bin/nirivana-fixture; "
        "${harness}/harness.sh'"
    )

    # Test restore on startup on the restore node. See AC-004 and EC-001.
    host_wl, host_ipc = start_session(restore)

    # Start the restore unit without a snapshot and let systemd evaluate
    # ConditionPathExists. Systemd must skip the unit on first boot. See EC-001.
    alice(restore, "systemctl --user start nirivana-restore.service")
    restore.wait_until_succeeds(
        alice_cmd(
            "systemctl --user show nirivana-restore.service -p ConditionResult --value | grep -q no"
        )
    )

    # Seed a minimal valid snapshot with an empty session document.
    restore.succeed("mkdir -p /home/alice/.local/share/nirivana")
    restore.succeed(
        "cat > /home/alice/.local/share/nirivana/session.json <<'EOF'\n"
        '{"version": 1, "outputs": {}, "workspaces": {}, "applications": [], "windows": {}}\n'
        "EOF"
    )

    # Restart the restore unit after the condition succeeds. It must run and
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

    # Test Home Manager delivery on the hm node. See AC-003.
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
