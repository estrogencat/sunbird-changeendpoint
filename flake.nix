{
  description = "phoenix, a plugin framework for Discord's Rust mobile client";

  inputs = {
    nixpkgs.url = "https://channels.nixos.org/nixpkgs-unstable/nixexprs.tar.zst";
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      nixpkgs,
      fenix,
      crane,
      ...
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
    in
    {
      packages = forAllSystems (
        system:
        import ./nix/packages.nix {
          pkgs = nixpkgs.legacyPackages.${system};
          fenix = fenix.packages.${system};
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            config = {
              allowUnfree = true;
              android_sdk.accept_license = true;
            };
          };
          android = import ./nix/android.nix { inherit pkgs; };
          toolchain =
            with fenix.packages.${system};
            combine [
              latest.cargo
              latest.clippy
              latest.rust-src
              latest.rustc
              latest.rustfmt
              targets.aarch64-linux-android.latest.rust-std
              targets.armv7-linux-androideabi.latest.rust-std
              targets.x86_64-linux-android.latest.rust-std
              targets.wasm32-unknown-unknown.latest.rust-std
            ];
        in
        {
          default = pkgs.mkShell {
            packages = [
              toolchain
              android.sdk
              pkgs.binaryen
              pkgs.cargo-ndk
              pkgs.esbuild
              pkgs.jdk_headless
              pkgs.nushell
              pkgs.rust-analyzer
              pkgs.typescript
              pkgs.wasm-bindgen-cli
            ];

            ANDROID_SDK_ROOT = android.sdkRoot;
            ANDROID_NDK_ROOT = android.ndkRoot;
            ANDROID_NDK_HOME = android.ndkRoot;
            LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
          };
        }
      );

      # Circus builds these on every patch set.
      checks.x86_64-linux = import ./nix/checks.nix {
        pkgs = import nixpkgs {
          system = "x86_64-linux";
          config = {
            allowUnfree = true;
            android_sdk.accept_license = true;
          };
        };
        crane = crane;
        fenix = fenix.packages.x86_64-linux;
      };

      formatter = forAllSystems (system: nixpkgs.legacyPackages.${system}.nixfmt);
    };
}
