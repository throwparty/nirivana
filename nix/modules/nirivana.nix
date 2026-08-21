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
  configFile = toml.generate "nirivana-config.toml" {
    snapshot_interval_secs = cfg.snapshotIntervalSecs;
    restore_timeout_secs = cfg.restoreTimeoutSecs;
    applications = cfg.applications;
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
        # Skip when a compositor session is already running (rebuild activation),
        # so restore does not duplicate windows that are already open.
        ConditionPathExistsGlob = "!/run/user/*/niri-*";
      };
      serviceConfig = {
        Type = "oneshot";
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
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "Per-app_id launch command overrides, taking precedence over inferred executables.";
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
