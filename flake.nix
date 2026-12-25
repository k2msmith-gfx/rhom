{
  description = "Rhom development shell";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-26.05";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils }:
    flake-utils.lib.eachDefaultSystem (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};

        # On Linux rustup's rustc needs nixpkgs' stdenv for a linker. On
        # Darwin the Xcode Command Line Tools provide one, and nixpkgs'
        # Darwin stdenv would export an SDK that collides with it.
        mkDevShell = if pkgs.stdenv.isDarwin then pkgs.mkShellNoCC else pkgs.mkShell;

        # LLVM 21, the version scm-llvm uses, so both projects share one
        # store path. Changing it means changing the llvm-sys version in
        # Cargo.toml and the LLVM_SYS_*_PREFIX name below to match.
        llvm = pkgs.llvmPackages_21;

        # Libraries that llvm-config tells the linker to pull in.
        llvmLinkLibs = with pkgs; [ libffi zlib libxml2 ];
      in {
        devShells.default = mkDevShell ({
          packages = with pkgs; [
            # Rust toolchain: managed by rustup, not nix.
            rustup
            pkg-config
            rust-analyzer
            cargo-nextest
            # `rhom build --wasm`: wasm-ld links a program with the runtime,
            # and wasmtime runs the result in the tests.
            llvm.lld
            wasmtime
          ];

          # Where `lib sdl = "SDL3"` in a Rhom program finds C libraries
          # (lib/sdl/sdl.rhom and lib/wgpu/wgpu.rhom).
          RHOM_LIBRARY_PATH = pkgs.lib.makeLibraryPath [ pkgs.sdl3 pkgs.wgpu-native ];

          LLVM_SYS_211_PREFIX = "${llvm.llvm.dev}";
          LIBRARY_PATH = pkgs.lib.makeLibraryPath llvmLinkLibs;

          # So rust-analyzer can find the stdlib source.
          RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
        } // pkgs.lib.optionalAttrs pkgs.stdenv.isLinux {
          # UNTESTED: on Linux wgpu-native opens the Vulkan loader by name
          # when it starts, so the loader must be where the system looks.
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath [ pkgs.vulkan-loader ];
        });
      });
}
