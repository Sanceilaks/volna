{
  description = "Volna music gateway";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, rust-overlay }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" "aarch64-darwin" ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
      packagesFor = system: import nixpkgs {
        inherit system;
        overlays = [ (import rust-overlay) ];
      };
      toolchainFor = pkgs: pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
    in
    {
      packages = forAllSystems (system:
        let
          pkgs = packagesFor system;
          toolchain = toolchainFor pkgs;
          rustPlatform = pkgs.makeRustPlatform {
            cargo = toolchain;
            rustc = toolchain;
          };
          volna = rustPlatform.buildRustPackage {
            pname = "volna";
            version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;
            src = pkgs.lib.fileset.toSource {
              root = ./.;
              fileset = pkgs.lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./crates
                ./LICENSE
                ./THIRD_PARTY_NOTICES.md
              ];
            };
            cargoLock.lockFile = ./Cargo.lock;
            nativeBuildInputs = [ pkgs.makeWrapper ];
            postInstall = ''
              wrapProgram $out/bin/volna \
                --set-default SSL_CERT_FILE ${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt
              install -Dm644 LICENSE $out/share/doc/volna/LICENSE
              install -Dm644 THIRD_PARTY_NOTICES.md $out/share/doc/volna/THIRD_PARTY_NOTICES.md
              install -Dm644 crates/providers/youtube/vendor/LICENSE \
                $out/share/doc/volna/yt-dlp-ejs-LICENSE
            '';
            cargoBuildFlags = [ "-p" "volna-server" ];
            # Run every adapter's fixture tests without contacting upstream services.
            cargoTestFlags = [ "--workspace" ];
            meta = {
              description = "Music metadata and audio streaming gateway";
              license = pkgs.lib.licenses.wtfpl;
              mainProgram = "volna";
              platforms = systems;
            };
          };
        in {
          inherit volna;
          default = volna;
        });

      apps = forAllSystems (system: {
        default = {
          type = "app";
          program = "${self.packages.${system}.volna}/bin/volna";
          meta.description = "Start the Volna HTTP server";
        };
      });

      devShells = forAllSystems (system:
        let pkgs = packagesFor system;
        in {
          default = pkgs.mkShell {
            packages = [ (toolchainFor pkgs) pkgs.pkg-config pkgs.cacert ];
          };
        });
    };
}
