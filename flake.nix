{
  description = "Dropline — local-first LAN and Tailscale file drop and clipboard sync";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  };

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          f {
            pkgs = import nixpkgs { inherit system; };
          }
        );
      cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
    in
    {
      packages = forAllSystems (
        { pkgs }:
        let
          runtimeLibs = with pkgs; [
            wayland
            libxkbcommon
            xorg.libX11
            xorg.libXcursor
            xorg.libXi
            xorg.libXrandr
            vulkan-loader
            libGL
          ];
          dropline = pkgs.rustPlatform.buildRustPackage {
            pname = "dropline";
            version = cargoToml.workspace.package.version;
            src = self;

            cargoLock.lockFile = ./Cargo.lock;
            doCheck = false;

            nativeBuildInputs = with pkgs; [
              makeWrapper
              pkg-config
            ];

            buildInputs = runtimeLibs;

            postInstall = ''
              install -Dm644 packaging/linux/io.github.novakr12.Dropline.desktop \
                "$out/share/applications/io.github.novakr12.Dropline.desktop"
              install -Dm644 packaging/linux/io.github.novakr12.Dropline.metainfo.xml \
                "$out/share/metainfo/io.github.novakr12.Dropline.metainfo.xml"
              install -Dm644 assets/dropline.svg \
                "$out/share/icons/hicolor/scalable/apps/io.github.novakr12.Dropline.svg"
              install -Dm644 packaging/linux/dropline.service \
                "$out/lib/systemd/user/dropline.service"
              substituteInPlace "$out/lib/systemd/user/dropline.service" \
                --replace-fail "/usr/bin/dropline" "$out/bin/dropline"
              install -Dm644 packaging/linux/dropline-headless.service \
                "$out/lib/systemd/user/dropline-headless.service"
              substituteInPlace "$out/lib/systemd/user/dropline-headless.service" \
                --replace-fail "/usr/bin/dropline" "$out/bin/dropline"
              install -Dm644 LICENSE "$out/share/licenses/dropline/LICENSE"
            '';

            postFixup = ''
              wrapProgram "$out/bin/dropline" \
                --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath runtimeLibs}"
            '';

            meta = with pkgs.lib; {
              description = "Local-first LAN and Tailscale file drop and clipboard sync";
              homepage = "https://github.com/novakr12/dropline";
              license = licenses.agpl3Plus;
              platforms = platforms.linux;
              mainProgram = "dropline";
            };
          };
        in
        {
          inherit dropline;
          default = dropline;
        }
      );

      apps = forAllSystems (
        { pkgs }:
        {
          default = {
            type = "app";
            program = "${self.packages.${pkgs.stdenv.hostPlatform.system}.default}/bin/dropline";
          };
        }
      );

      devShells = forAllSystems (
        { pkgs }:
        {
          default = pkgs.mkShell {
            inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.default ];
            packages = with pkgs; [
              cargo
              rustc
              rustfmt
              clippy
            ];
          };
        }
      );
    };
}
