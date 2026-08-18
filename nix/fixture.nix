# Nix-built fixture binary for the T-015 integration harness and the VM test.
#
# The fixture is a standalone winit crate (integration/fixture) so the harness
# can seed a deterministic multi-window application without pulling winit into
# the main workspace. winit's wayland backend needs wayland-scanner and
# libwayland-client at build time; libxkbcommon is dlopen'd at runtime and
# carried via RUNPATH.
{ pkgs, rustToolchain }:
let
  rustPlatform = pkgs.makeRustPlatform {
    cargo = rustToolchain;
    rustc = rustToolchain;
  };
in
rustPlatform.buildRustPackage {
  pname = "nirivana-fixture";
  version = "0.1.0";

  src = ../integration/fixture;

  nativeBuildInputs = [
    pkgs.pkg-config
    pkgs.wayland
    pkgs.libxkbcommon
  ];

  # winit dlopens libwayland-client and libxkbcommon at runtime (they are not
  # linked at build time), so they must be on the RUNPATH or every connection
  # fails with NoWaylandLib/XKBNotFound. niri spawns children with the
  # compositor's environment, so a caller-side LD_LIBRARY_PATH does not reach
  # a host-spawned fixture.
  postFixup = ''
    ${pkgs.patchelf}/bin/patchelf --add-rpath \
      ${
        pkgs.lib.makeLibraryPath [
          pkgs.wayland
          pkgs.libxkbcommon
        ]
      } \
      $out/bin/nirivana-fixture
  '';

  cargoHash = "sha256-lx6tYEyYZx/cwUQByevBwubJl9pw4XQRnFsLSVkdgHo=";

  meta = {
    description = "Deterministic winit window fixture for the T-015 integration harness";
    license = pkgs.lib.licenses.mit;
    mainProgram = "nirivana-fixture";
  };
}
