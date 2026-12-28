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
    packages = forAllSystems (
      system: let
        pkgs = import nixpkgs {inherit system;};
        runtimeLibs = with pkgs; [
          wayland
          vulkan-loader
          libxkbcommon
          libX11
          dbus
          onnxruntime
          alsa-lib
          sqlite
        ];
      in {
        default = pkgs.rustPlatform.buildRustPackage {
          pname = "leaf";
          version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;
          src = self;

          cargoLock = {
            lockFile = ./Cargo.lock;
            allowBuiltinFetchGit = true;
          };

          nativeBuildInputs = with pkgs; [
            pkg-config
            gnumake
            mold
            llvmPackages.libclang
            makeWrapper
          ];

          buildInputs = with pkgs; [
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
            dbus
            onnxruntime
            alsa-lib
            sqlite
          ];

          LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
          BINDGEN_EXTRA_CLANG_ARGS = "-I${pkgs.glibc.dev}/include -I${pkgs.llvmPackages.clang}/resource-root/include";
          ORT_DYLIB_PATH = "${pkgs.onnxruntime}/lib/libonnxruntime.so";
          RUSTFLAGS = "-C link-arg=-fuse-ld=mold";

          postInstall = ''
            install -Dm644 assets/leaf.desktop $out/share/applications/leaf.desktop
            install -Dm644 assets/leaf.svg $out/share/icons/hicolor/scalable/apps/leaf.svg
            install -Dm644 assets/leaf.png $out/share/icons/hicolor/256x256/apps/leaf.png
            wrapProgram $out/bin/leaf \
              --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath runtimeLibs}" \
              --prefix PATH : "${pkgs.lib.makeBinPath [pkgs.tesseract]}" \
              --set-default ORT_DYLIB_PATH "${pkgs.onnxruntime}/lib/libonnxruntime.so" \
              --set-default VK_LOADER_DRIVERS_DISABLE "*panfrost*,*virtio*,*gfxstream*"
          '';

          doCheck = false;

          meta = with pkgs.lib; {
            description = "Keyboard-first Linux reader for PDF, EPUB, and CBZ";
            homepage = "https://github.com/71zenith/leaf";
            license = licenses.mit;
            platforms = ["x86_64-linux"];
            mainProgram = "leaf";
          };
        };
      }
    );

    apps = forAllSystems (system: {
      default = {
        type = "app";
        program = "${self.packages.${system}.default}/bin/leaf";
      };
    });

    checks = forAllSystems (system: {
      default = self.packages.${system}.default;
    });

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

            # External runtime tools (OCR pipe)
            tesseract

            # Formatting and target-dir pruning for this flake
            alejandra
            cargo-sweep
            just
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

            # rusqlite's libsqlite3-sys links -lsqlite3
            sqlite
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
            sqlite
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
            export VK_LOADER_DRIVERS_DISABLE="''${VK_LOADER_DRIVERS_DISABLE:-*panfrost*,*virtio*,*gfxstream*}"
          '';
        };
      }
    );
  };
}
