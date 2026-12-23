{
  description = "leaf — keyboard-first Linux reader for PDF, EPUB, and CBZ";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs = {
    self,
    nixpkgs,
  }: let
    systems = ["x86_64-linux"];
    forAllSystems = nixpkgs.lib.genAttrs systems;
  in {
    devShells = forAllSystems (
      system: let
        pkgs = import nixpkgs {inherit system;};
      in {
        default = pkgs.mkShell {
          packages = with pkgs; [
            # Rust toolchain (matches edition 2024 in workspace Cargo.toml)
            rustc
            cargo
            clippy
            rustfmt
            rust-analyzer

            # Build tools probed by build scripts (mupdf-sys runs GNU make,
            # bindgen via libclang, several crates via pkg-config)
            pkg-config
            gnumake
            mold
            llvmPackages.libclang

            # Formatting for this flake
            alejandra
          ];

          buildInputs = with pkgs; [
            # Link-time / pkg-config dependencies of iced-wgpu stack and
            # font-kit (system-fonts feature of mupdf)
            wayland
            libxkbcommon
            vulkan-loader
            libX11
            fontconfig
            freetype
            expat
            zlib
            libpng
            brotli

            # rfd's xdg-desktop-portal backend dlopens libdbus at runtime
            dbus

            # Pocket TTS ONNX runtime (load-dynamic) and audio output
            onnxruntime
            alsa-lib
          ];

          # bindgen (used by mupdf-sys/clang-sys) invokes libclang directly,
          # bypassing the stdenv compiler wrapper, so it needs explicit paths.
          # Everything is derived from nixpkgs attributes — no store hashes.
          LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
          BINDGEN_EXTRA_CLANG_ARGS = "-I${pkgs.glibc.dev}/include -I${pkgs.llvmPackages.clang}/resource-root/include";
          ORT_DYLIB_PATH = "${pkgs.onnxruntime}/lib/libonnxruntime.so";

          # winit/ash/xkbcommon-dl dlopen libwayland-client, libvulkan and
          # libxkbcommon at runtime, and rfd's portal backend dlopens
          # libdbus-1 for the file dialog — these are not DT_NEEDED, so the
          # stdenv wrapper does not add them to RUNPATH (without this, the
          # binary panics with NoWaylandLib / the dialog silently fails).
          RUSTFLAGS = "-C link-arg=-fuse-ld=mold -C link-arg=-Wl,-rpath,${pkgs.lib.makeLibraryPath (with pkgs; [
            wayland
            vulkan-loader
            libxkbcommon
            dbus
            onnxruntime
            alsa-lib
          ])}";

          shellHook = ''
            export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath (with pkgs; [
              wayland
              vulkan-loader
              libxkbcommon
              libX11
              dbus
              onnxruntime
              alsa-lib
            ])}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
          '';
        };
      }
    );
  };
}
