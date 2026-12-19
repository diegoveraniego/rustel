{
  description = "Rustel Studio development environment with native audio, visuals and LAN collaboration";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { nixpkgs, rust-overlay, ... }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
    in {
      devShells = nixpkgs.lib.genAttrs systems (system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          };
          toolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;

          # Linked by ALSA, MIDI, gamepads and D-Bus.
          nativeLibraries = with pkgs; [
            alsa-lib
            dbus
            udev
          ];

          # Winit, the clipboard and Hydra load these at runtime on Linux.
          runtimeLibraries = with pkgs; [
            vulkan-loader
            libGL
            wayland
            libxkbcommon
            libx11
            libxcursor
            libxi
            libxrandr
            libxext
            libxcb
          ];
        in {
          default = pkgs.mkShell {
            nativeBuildInputs = [
              toolchain
              pkgs.pkg-config
              pkgs.git
            ];

            buildInputs = nativeLibraries ++ runtimeLibraries;

            # The GPU driver is supplied by NixOS's graphics configuration.
            # Keep the loader and window-system libraries available for dlopen.
            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (nativeLibraries ++ runtimeLibraries) + ":/run/opengl-driver/lib";
            SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";

            # Keep build outputs outside a source archive so repeated flake
            # evaluation doesn't copy a multi-gigabyte target directory.
            shellHook = ''
              if [ -z "''${CARGO_TARGET_DIR:-}" ]; then
                export CARGO_TARGET_DIR="''${XDG_CACHE_HOME:-$HOME/.cache}/rustel-lan/target"
              fi
            '';
          };
        });
    };
}
