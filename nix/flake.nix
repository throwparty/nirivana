{
  description = "Save and restore Niri sessions with Nirivana";

  inputs = {
    flake-utils.url = "github:numtide/flake-utils";
    nixpkgs.url = "github:NixOS/nixpkgs/release-25.11";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    home-manager = {
      url = "github:nix-community/home-manager/release-25.11";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    throwparty = {
      url = "git+ssh://git@github.com/throwparty/nix";
      inputs.flake-utils.follows = "flake-utils";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      flake-utils,
      nixpkgs,
      rust-overlay,
      throwparty,
      home-manager,
      self,
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        pkgs = import nixpkgs {
          inherit system;
          overlays = [
            (import rust-overlay)
          ];
        };
        rustToolchain = pkgs.rust-bin.stable.latest.default;
        inherit (pkgs.lib) getExe getExe';
      in
      {
        devShells.default =
          let
            inherit (throwparty.devShells.${system}) commonTools githubActions nodejs_24;
            inherit (throwparty.lib) mergeShells mkToolVersions;
            inherit (pkgs)
              cargo-auditable
              cargo-binstall
              cargo-deny
              mdformat
              nixfmt
              pkg-config
              ;
            toolVersions = mkToolVersions {
              inherit pkgs;
              name = "default";
              commands = ''
                ${getExe mdformat} --version
                ${getExe nixfmt} --version
                ${getExe pkg-config} --version
                ${getExe' rustToolchain "cargo"} --version
                ${getExe' rustToolchain "rustc"} --version
                printf "cargo-binstall %s\n" "$(${getExe cargo-binstall} --version 2>/dev/null || true)"
              '';
            };
            tools = pkgs.mkShell {
              nativeBuildInputs = [
                cargo-auditable
                cargo-binstall
                cargo-deny
                mdformat
                nixfmt
                pkg-config
                rustToolchain
              ];
              shellHook = ''
                cat ${toolVersions}
              '';
            };
          in
          mergeShells [
            commonTools
            githubActions
            nodejs_24
            tools
          ];

        packages.default =
          (pkgs.makeRustPlatform {
            cargo = rustToolchain;
            rustc = rustToolchain;
          }).buildRustPackage
            rec {
              pname = "nirivana";
              version = "0.1.0";

              src = ../.;

              nativeBuildInputs = [
                pkgs.makeWrapper
                pkgs.pkg-config
              ];
              cargoHash = "sha256-vKwGv3pdOgvJmAnq7aQU0wu/+vOL5zMh4qTUVOEeAj0=";

              meta = {
                description = "Save and restore Niri sessions";
                license = pkgs.lib.licenses.mit;
                mainProgram = "nirivana";
              };
            };

        checks.default = self.packages.${system}.default;

        checks.vm-test = import ./vm-test.nix {
          inherit pkgs;
          nirivana = self.packages.${system}.default;
          fixture = self.packages.${system}.fixture;
          nixosModule = self.nixosModules.default;
          homeManagerModule = self.homeManagerModules.default;
          homeManagerNixosModule = home-manager.nixosModules.home-manager;
        };

        packages.fixture = import ./fixture.nix { inherit pkgs rustToolchain; };
      }
    )
    // {
      nixosModules.default =
        {
          config,
          lib,
          pkgs,
          ...
        }:
        let
          cfg = config.services.nirivana;
        in
        {
          imports = [ ./modules/nirivana.nix ];

          # Install the package system-wide on NixOS and pass the immutable
          # store config to both units.
          config = lib.mkIf cfg.enable {
            services.nirivana.package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.default;
            environment.systemPackages = [ cfg.package ];
            systemd.user.services = lib.mkMerge [
              cfg.units
              {
                nirivana.serviceConfig.ExecStart = lib.mkForce "${cfg.package}/bin/nirivana daemon --config ${cfg.configFile}";
              }
              (lib.mkIf cfg.restoreOnStartup {
                nirivana-restore.serviceConfig.ExecStart = lib.mkForce "${cfg.package}/bin/nirivana restore --config ${cfg.configFile}";
              })
            ];
          };
        };

      homeManagerModules.default =
        {
          config,
          lib,
          pkgs,
          ...
        }:
        let
          cfg = config.services.nirivana;
          # Convert NixOS unit attributes to Home Manager's capitalized sections.
          # X-RestartIfChanged prevents sd-switch from starting or restarting
          # nirivana-restore during activation. Restore runs only at session start.
          toSections = _: u: {
            Unit =
              u.unitConfig
              // lib.optionalAttrs (u ? restartIfChanged) {
                "X-RestartIfChanged" = u.restartIfChanged;
              };
            Service = u.serviceConfig;
            Install.WantedBy = u.wantedBy or [ ];
          };
        in
        {
          imports = [ ./modules/nirivana.nix ];

          # Install the package in the Home Manager user profile and write the
          # default config so the CLI does not need --config.
          config = lib.mkIf cfg.enable {
            services.nirivana.package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.default;
            home.packages = [ cfg.package ];
            xdg.configFile."nirivana/config.toml".source = cfg.configFile;
            systemd.user.services = lib.mapAttrs toSections cfg.units;
          };
        };

      overlays.default = final: prev: {
        compass = self.packages.${final.system}.default;
      };
    };
}
