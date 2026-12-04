# Build the fixture for the T-015 integration harness and VM test.
#
# Keep the winit crate in integration/fixture so the main workspace does not
# depend on winit. The harness uses it to create a deterministic multi-window
# application. Winit's Wayland backend needs wayland-scanner and
# libwayland-client at build time. It loads libxkbcommon at runtime, so the
# binary carries that library in RUNPATH.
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

  # Winit loads libwayland-client and libxkbcommon at runtime instead of linking
  # them at build time. Add both to RUNPATH so connections do not fail with
  # NoWaylandLib or XKBNotFound. Niri spawns children with the compositor's
  # environment, so a caller's LD_LIBRARY_PATH does not reach a fixture spawned
  # by the host compositor.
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
