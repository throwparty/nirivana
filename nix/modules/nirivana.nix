# Shared NixOS/Home Manager module for nirivana.
#
# Both NixOS and Home Manager provide `systemd.user.services`, so a single
# module body will define the service units in both contexts. This file
# declares the option surface and renders the daemon config to TOML. The
# rendered config is exposed through the internal `configFile` option so the
# delivery wrappers (T-004) can hand it to the daemon with --config, or write
# it to xdg.configFile. The service units and delivery wiring are added in
# T-003.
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
  };

  config.services.nirivana.configFile = configFile;
}
