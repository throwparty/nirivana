{
  description = "throwparty/compass";

  inputs = {
    flake-utils.url = "github:numtide/flake-utils";
    nixpkgs.url = "github:NixOS/nixpkgs/release-25.11";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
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
              pname = "compass";
              version = "0.1.0";

              src = ../.;

              nativeBuildInputs = [
                pkgs.makeWrapper
                pkgs.pkg-config
              ];
              cargoHash = "sha256-HUoZM08pkQrIJkIbbPtGbqDceWnwcob20n90NZ49nj4=";

              meta = {
                description = "Let your computer remember which applications to open different URLs in";
                license = pkgs.lib.licenses.mit;
                mainProgram = "compass";
              };
            };

        checks.default = self.packages.${system}.default;
      }
    )
    // {
      overlays.default = final: prev: {
        compass = self.packages.${final.system}.default;
      };
    };
}
