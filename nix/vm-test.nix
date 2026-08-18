# NixOS VM test for the nirivana modules (FR-008).
#
# The machine node boots host niri on the virtual display (virtio-gpu via
# hardware.graphics.enable), starts the module's daemon unit through
# graphical-session.target, and runs the adapted T-015 harness against a
# nested niri session to exercise the full snapshot, close-windows, restore
# cycle (AC-001, AC-002, AC-005).
#
# The daemon only writes a snapshot when the session model changes (no write
# on a static session), so the test spawns a fixture window in the host
# session before asserting the snapshot file appears.
{
  pkgs,
  nirivana,
  fixture,
  nixosModule,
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
      imports = [ nixosModule ];

      services.nirivana = {
        enable = true;
        snapshotIntervalSecs = 1;
        restoreOnStartup = false;
        applications = {
          "com.test.nirivana-fixture" =
            "${fixture}/bin/nirivana-fixture --count 3 --app-id com.test.nirivana-fixture";
        };
      };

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

  testScript = ''
    import re
    import time

    def wait_for_log(pattern, timeout=60):
        deadline = time.time() + timeout
        while time.time() < deadline:
            status, _ = machine.execute(f"grep -q '{pattern}' /tmp/host-niri.log")
            if status == 0:
                return
            time.sleep(1)
        # EC-004: fail with the compositor log rather than hanging.
        machine.succeed("cat /tmp/host-niri.log >&2")
        raise Exception(f"timed out waiting for '{pattern}' in host niri log")

    start_all()

    # --- alice's systemd user session -------------------------------------
    machine.wait_for_unit("multi-user.target")
    machine.succeed("systemctl start user@1000.service")
    machine.wait_for_unit("user@1000.service")

    # --- host niri on the virtual display ----------------------------------
    # Started by alice's tty1 login shell (services.getty.autologinUser +
    # programs.bash.loginShellInit); just wait for it to come up.
    wait_for_log("listening on Wayland socket")
    wait_for_log("IPC listening on")

    host_wl = machine.succeed(
        "sed -n 's/.*listening on Wayland socket: \\([^ ]*\\).*/\\1/p' /tmp/host-niri.log | tail -1"
    ).strip()
    host_ipc = machine.succeed(
        "sed -n 's/.*IPC listening on: \\([^ ]*\\).*/\\1/p' /tmp/host-niri.log | tail -1"
    ).strip()

    # --- import the session env, start the module's units -----------------
    # Mirrors niri's systemd integration (EC-003): NIRI_SOCKET must reach the
    # user manager so the daemon unit can connect to the compositor.
    machine.succeed(
        "su - alice -c 'export XDG_RUNTIME_DIR=/run/user/1000; "
        "export DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus; "
        f"NIRI_SOCKET={host_ipc} WAYLAND_DISPLAY={host_wl} "
        "systemctl --user import-environment NIRI_SOCKET WAYLAND_DISPLAY'"
    )
    # Start the daemon unit directly. graphical-session.target ships with
    # RefuseManualStart=yes (only niri-session activates it, via niri.service's
    # BindsTo), so the test drives the unit on its own.
    machine.succeed(
        "su - alice -c 'export XDG_RUNTIME_DIR=/run/user/1000; "
        "export DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus; "
        "systemctl --user start nirivana.service'"
    )

    # --- AC-001: the daemon unit is active --------------------------------
    machine.wait_until_succeeds(
        "su - alice -c 'export XDG_RUNTIME_DIR=/run/user/1000; "
        "export DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus; "
        "systemctl --user is-active nirivana.service'"
    )

    # --- AC-002: the generated config carries the module's values ---------
    exec_start = machine.succeed(
        "su - alice -c 'export XDG_RUNTIME_DIR=/run/user/1000; "
        "export DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus; "
        "systemctl --user show nirivana.service -p ExecStart --value'"
    )
    m = re.search(r"--config (\S+)", exec_start)
    assert m is not None, f"no --config in ExecStart: {exec_start}"
    config_path = m.group(1)
    machine.succeed(f"grep -q 'snapshot_interval_secs = 1' {config_path}")
    machine.succeed(f"grep -q 'restore_timeout_secs = 30' {config_path}")
    machine.succeed(f"grep -q 'com.test.nirivana-fixture' {config_path}")

    # --- AC-001: the daemon writes a snapshot once the model changes ------
    machine.succeed(
        f"su - alice -c 'NIRI_SOCKET={host_ipc} niri msg action spawn -- "
        "${fixture}/bin/nirivana-fixture --count 1 --app-id com.test.nirivana-fixture'"
    )
    machine.wait_until_succeeds("test -s /home/alice/.local/share/nirivana/session.json")

    # --- AC-005: the full snapshot, close-windows, restore cycle ----------
    machine.succeed(
        "su - alice -c 'export XDG_RUNTIME_DIR=/run/user/1000; "
        f"export WAYLAND_DISPLAY={host_wl}; "
        "export NIRIVANA_BIN=${nirivana}/bin/nirivana; "
        "export FIXTURE_BIN=${fixture}/bin/nirivana-fixture; "
        "${harness}/harness.sh'"
    )
  '';
}
