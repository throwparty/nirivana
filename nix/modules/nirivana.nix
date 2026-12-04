# Define shared NixOS and Home Manager options for nirivana.
#
# NixOS represents systemd user units with wantedBy, unitConfig, and
# serviceConfig. Home Manager uses [Unit], [Service], and [Install]. The shared
# module defines each unit once under the internal `units` option. The NixOS
# wrapper installs the package with environment.systemPackages and passes
# --config <store path> in ExecStart. The Home Manager wrapper installs the
# package with home.packages and writes the default config with xdg.configFile.
# See T-004.
#
# Enable only one of these modules. See EC-002. Niri imports $NIRI_SOCKET into
# the systemd user manager at startup, and the daemon reads it from the session
# environment. The service fails at startup when Niri's systemd integration is
# absent. See EC-003.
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
        Description = "Nirivana snapshot daemon";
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
      # Run this one-shot restore unit only when the graphical session starts.
      # Do not start or restart it during NixOS or Home Manager activation.
      restartIfChanged = false;
      unitConfig = {
        Description = "Nirivana session restore";
        PartOf = [ "graphical-session.target" ];
        After = [
          "graphical-session.target"
          "nirivana.service"
        ];
        # Systemd skips restore on first boot when no snapshot exists. See EC-001.
        ConditionPathExists = "%h/.local/share/nirivana/session.json";
      };
      serviceConfig = {
        Type = "oneshot";
        # Restore once per Niri session. Key the marker by the NIRI socket inode
        # and store it in the per-login runtime directory. A Niri restart uses a
        # new socket inode and therefore a new marker. Home Manager activation,
        # daemon-reload, and manual restarts reuse the marker and do not replay
        # restore. Delete /run/user/$UID/nirivana-restore-*.started to retry.
        #
        # Put ExecCondition in [Service] because systemd ignores it in [Unit].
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
      description = "Minimum number of seconds between daemon snapshot writes.";
    };
    restoreTimeoutSecs = lib.mkOption {
      type = lib.types.int;
      default = 30;
      description = "Maximum number of seconds that restore waits for windows after each launch. After the deadline, restore stops waiting for that launch's windows and continues. The per-window policy applies this timeout separately to every recorded window.";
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
      description = "Launch policies and command overrides keyed by app_id. A configured command replaces the inferred executable.";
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
                      description = "The app_id used for session detection and fallback window matching.";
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
      description = "Whether to restore the previous session when the graphical session starts.";
    };
    # Delivery wrappers consume this generated daemon config. See T-004.
    configFile = lib.mkOption {
      type = lib.types.package;
      internal = true;
      description = "The generated daemon config file.";
    };
    # Delivery wrappers consume these NixOS-form systemd units. See T-004.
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
