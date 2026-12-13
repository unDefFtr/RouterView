{
  description = "RouterView development and runtime environments";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay.url = "github:oxalica/rust-overlay";
    rust-overlay.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forEachSystem = nixpkgs.lib.genAttrs systems;
    in
    {
      formatter = forEachSystem (system: nixpkgs.legacyPackages.${system}.nixfmt-rfc-style);

      packages = forEachSystem (
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          };
          lib = pkgs.lib;
          rustToolchain = pkgs.rust-bin.stable."1.91.1".default.override {
            extensions = [
              "clippy"
              "rustfmt"
            ];
          };
          rustPlatform = pkgs.makeRustPlatform {
            rustc = rustToolchain;
            cargo = rustToolchain;
          };
          backend = rustPlatform.buildRustPackage {
            pname = "routerview-backend";
            version = "0.2.1";
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;
            buildPhase = ''
              runHook preBuild
              cargo build --locked --release --package routerview-backend
              runHook postBuild
            '';
            installPhase = ''
              runHook preInstall
              install -Dm0755 target/release/routerview-backend $out/bin/routerview-backend
              runHook postInstall
            '';
            meta = {
              description = "RouterView RouterOS monitoring backend";
              mainProgram = "routerview-backend";
              platforms = systems;
            };
          };
          nodejs = pkgs.nodejs_24;
          pnpm = pkgs.pnpm_10;
          frontend = pkgs.stdenvNoCC.mkDerivation {
            pname = "routerview-frontend";
            version = "0.2.1";
            src = ./frontend;
            pnpmDeps = pkgs.fetchPnpmDeps {
              pname = "routerview-frontend";
              version = "0.2.1";
              src = ./frontend;
              inherit pnpm;
              fetcherVersion = 3;
              hash = "sha256-2FVz4Bbyb0NhRE1ZJ3QqKH3eoU+cxS+5ipwcKc3lrxM=";
            };
            nativeBuildInputs = [
              nodejs
              pnpm
              pkgs.pnpmConfigHook
            ];
            strictDeps = true;
            env.npm_config_manage_package_manager_versions = "false";
            buildPhase = ''
              runHook preBuild
              pnpm build
              runHook postBuild
            '';
            installPhase = ''
              runHook preInstall
              mkdir -p $out/share/routerview-frontend
              cp -R dist/. $out/share/routerview-frontend/
              runHook postInstall
            '';
            meta = {
              description = "RouterView frontend static assets";
              platforms = systems;
            };
          };
          caddyAvailable = lib.meta.availableOn pkgs.stdenv.hostPlatform pkgs.caddy;
          caddy = pkgs.stdenvNoCC.mkDerivation {
            pname = "routerview-caddy";
            version = pkgs.caddy.version;
            dontUnpack = true;
            nativeBuildInputs = [ pkgs.makeWrapper ];
            installPhase = ''
              runHook preInstall
              mkdir -p $out/etc/caddy $out/bin
              substitute ${./deploy/Caddyfile} $out/etc/caddy/Caddyfile \
                --replace-fail 'backend:3001' '127.0.0.1:3001' \
                --replace-fail 'root * /srv' 'root * ${frontend}/share/routerview-frontend'
              makeWrapper ${pkgs.caddy}/bin/caddy $out/bin/routerview-caddy \
                --add-flags "run --config $out/etc/caddy/Caddyfile --adapter caddyfile"
              runHook postInstall
            '';
            meta = {
              description = "RouterView standalone Caddy frontend runtime";
              mainProgram = "routerview-caddy";
              platforms = lib.platforms.unix;
            };
          };
          caddyPackages = lib.optionalAttrs caddyAvailable {
            routerview-caddy = caddy;
          };
        in
        {
          routerview-backend = backend;
          routerview-frontend = frontend;
          default = backend;
        }
        // caddyPackages
      );

      devShells = forEachSystem (
        system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          };
          rustToolchain = pkgs.rust-bin.stable."1.91.1".default.override {
            extensions = [
              "clippy"
              "rustfmt"
            ];
          };
        in
        {
          default = pkgs.mkShell {
            packages = [
              rustToolchain
              pkgs.nodejs_24
              pkgs.pnpm_10
              pkgs.just
              pkgs.openssl
              pkgs.curl
              pkgs.sqlite
              pkgs.git
            ];
          };
        }
      );

      apps = forEachSystem (
        system:
        let
          packages = self.packages.${system};
        in
        {
          backend = {
            type = "app";
            program = "${packages.routerview-backend}/bin/routerview-backend";
          };
          default = self.apps.${system}.backend;
        }
        // nixpkgs.lib.optionalAttrs (packages ? routerview-caddy) {
          caddy = {
            type = "app";
            program = "${packages.routerview-caddy}/bin/routerview-caddy";
          };
        }
      );
    };
}
