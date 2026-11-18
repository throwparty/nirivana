# Shared NixOS/Home Manager module for nirivana.
#
# Both NixOS and Home Manager provide systemd user units, but with different
# option shapes: NixOS uses wantedBy/unitConfig/serviceConfig, Home Manager
# uses the capitalized [Unit]/[Service]/[Install] sections. So the shared
# module defines the units once, in NixOS-canonical form, under the internal
# `units` option. The delivery wrappers (T-004) map them into their context:
# nixos installs the package via environment.systemPackages and passes
# --config <store path> in ExecStart; home installs via home.packages and
# writes the config to xdg.configFile at the default path.
#
# The modules are mutually exclusive: enable one or the other, never both
# (EC-002). The daemon reads $NIRI_SOCKET from the session environment, which
# niri imports into the systemd user manager at startup; without niri's
# systemd integration the service fails fast (EC-003).
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.nirivana;
  toml = pkgs.formats.toml { };
  policyType = lib.types.enum [
    "single"
    "session"
    "per-window"
    "ignore"
  ];
  sizeType = lib.types.addCheck (lib.types.listOf lib.types.float) (size: builtins.length size == 2);
  indexType = lib.types.addCheck lib.types.int (index: index >= 1 && index <= 255);
  clean = attrs: lib.filterAttrs (_: value: value != null && value != { } && value != [ ]) attrs;
  restoreSessionMarker = pkgs.writeShellScript "nirivana-restore-session" ''
    set -eu
    runtime="''${XDG_RUNTIME_DIR:?XDG_RUNTIME_DIR is not set}"
    socket="''${NIRI_SOCKET:-}"
    if [ -n "$socket" ] && [ -e "$socket" ]; then
      key="$(${pkgs.coreutils}/bin/stat -c %i "$socket")"
    else
      key="unknown"
    fi
    marker="$runtime/nirivana-restore-$key.started"
    case "''${1:-mark}" in
      check) [ ! -e "$marker" ] ;;
      mark) : > "$marker" ;;
      *) exit 2 ;;
    esac
  '';
  applications = lib.mapAttrs (_: app: clean app) cfg.applications;
  presets = lib.mapAttrsToList (
    name: preset:
    clean {
      inherit name;
      inherit (preset) workspace output index;
      windows = map (window: clean window) preset.windows;
    }
  ) cfg.presets;
  configFile = toml.generate "nirivana-config.toml" {
    snapshot_interval_secs = cfg.snapshotIntervalSecs;
    restore_timeout_secs = cfg.restoreTimeoutSecs;
    inherit applications presets;
  };
  unitDefs = {
    nirivana = {
      wantedBy = [ "graphical-session.target" ];
      unitConfig = {
        Description = "Nirivana session management daemon";
        PartOf = [ "graphical-session.target" ];
        After = [ "graphical-session.target" ];
      };
      serviceConfig = {
        Type = "simple";
        ExecStart = "${cfg.package}/bin/nirivana daemon";
        Restart = "on-failure";
      };
    };
    nirivana-restore = {
      wantedBy = [ "graphical-session.target" ];
      # Do not restart or start during NixOS / Home Manager activation;
      # restore is session-start only (one-shot, graphical-session-bound).
      restartIfChanged = false;
      unitConfig = {
        Description = "Nirivana session restore";
        PartOf = [ "graphical-session.target" ];
        After = [
          "graphical-session.target"
          "nirivana.service"
        ];
        # Skipped cleanly on first boot, when no snapshot exists yet (EC-001).
        ConditionPathExists = "%h/.local/share/nirivana/session.json";
      };
      serviceConfig = {
        Type = "oneshot";
        # Only one restore per Niri session. The marker is keyed by the NIRI
        # socket inode and lives in the per-login runtime directory, so a Niri
        # restart gets a fresh marker while a Home Manager activation,
        # daemon-reload, or manual restart does not replay the restore. Remove
        # /run/user/$UID/nirivana-restore-*.started to force a retry.
        #
        # ExecCondition belongs in [Service]; systemd ignores it in [Unit].
        ExecCondition = "${restoreSessionMarker} check";
        ExecStartPre = "${restoreSessionMarker} mark";
        ExecStart = "${cfg.package}/bin/nirivana restore";
      };
    };
  };
in
{
  options.services.nirivana = {
    enable = lib.mkEnableOption "the nirivana session management daemon";
    package = lib.mkOption {
      type = lib.types.package;
      description = "The nirivana package to run.";
    };
    snapshotIntervalSecs = lib.mkOption {
      type = lib.types.int;
      default = 300;
      description = "Minimum interval between daemon snapshot writes.";
    };
    restoreTimeoutSecs = lib.mkOption {
      type = lib.types.int;
      default = 30;
      description = "How long restore waits for an application's recorded windows.";
    };
    applications = lib.mkOption {
      type = lib.types.attrsOf (
        lib.types.submodule {
          options = {
            command = lib.mkOption {
              type = lib.types.nullOr (lib.types.listOf lib.types.str);
              default = null;
              description = ''
                Command and argv, without shell interpretation. When null,
                restore falls back to the executable inferred from the
                recorded process, so a policy can be set without naming a
                command.
              '';
            };
            policy = lib.mkOption {
              type = policyType;
              default = "single";
              description = "How restore handles this application's windows.";
            };
            cwd = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              description = "Working directory for launches.";
            };
            env = lib.mkOption {
              type = lib.types.attrsOf lib.types.str;
              default = { };
              description = "Extra environment variables for launches.";
            };
          };
        }
      );
      default = { };
      description = "Per-app_id launch policy and command overrides, taking precedence over inferred executables.";
    };
    presets = lib.mkOption {
      type = lib.types.attrsOf (
        lib.types.submodule {
          options = {
            workspace = lib.mkOption {
              type = lib.types.str;
              description = "Target Niri workspace name.";
            };
            output = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              description = "Output to place the workspace on.";
            };
            index = lib.mkOption {
              type = lib.types.nullOr indexType;
              default = null;
              description = "1-based workspace position on its output.";
            };
            windows = lib.mkOption {
              type = lib.types.listOf (
                lib.types.submodule {
                  options = {
                    command = lib.mkOption {
                      type = lib.types.listOf lib.types.str;
                      description = "Command and argv, after {variable} substitution.";
                    };
                    app_id = lib.mkOption {
                      type = lib.types.nullOr lib.types.str;
                      default = null;
                      description = "app_id for session detection and matching fallback.";
                    };
                    policy = lib.mkOption {
                      type = policyType;
                      default = "single";
                      description = "Launch policy for this preset window.";
                    };
                    cwd = lib.mkOption {
                      type = lib.types.nullOr lib.types.str;
                      default = null;
                      description = "Working directory, after {variable} substitution.";
                    };
                    env = lib.mkOption {
                      type = lib.types.attrsOf lib.types.str;
                      default = { };
                      description = "Environment variables, after {variable} substitution.";
                    };
                    size = lib.mkOption {
                      type = lib.types.nullOr sizeType;
                      default = null;
                      description = "Window size as [width, height] fractions of the working area.";
                    };
                  };
                }
              );
              default = [ ];
              description = "Windows to open, in order.";
            };
          };
        }
      );
      default = { };
      description = "Named workspace presets, keyed by preset name.";
    };
    restoreOnStartup = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Restore the previous session at graphical-session start.";
    };
    # The rendered daemon config, consumed by the delivery wrappers (T-004).
    configFile = lib.mkOption {
      type = lib.types.package;
      internal = true;
      description = "The generated daemon config file.";
    };
    # The systemd units in NixOS-canonical form, consumed by the wrappers (T-004).
    units = lib.mkOption {
      type = lib.types.attrs;
      internal = true;
      description = "The generated systemd user units.";
    };
  };

  config = lib.mkIf cfg.enable {
    services.nirivana.configFile = configFile;
    services.nirivana.units = {
      nirivana = unitDefs.nirivana;
    }
    // lib.optionalAttrs cfg.restoreOnStartup { nirivana-restore = unitDefs.nirivana-restore; };
  };
}
