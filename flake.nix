{
  description = "jig, a Kubernetes integration test runner";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  # Unused by the outputs below. It is here so default.nix and shell.nix, which serve non-flake
  # users, pin flake-compat from flake.lock rather than fetch an unpinned revision. `nix flake
  # update` keeps that pin current; do not remove this as a dead input.
  inputs.flake-compat.url = "github:edolstra/flake-compat";
  inputs.flake-compat.flake = false;

  outputs =
    { nixpkgs, ... }:
    let
      inherit (nixpkgs) lib;

      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];

      forEachSystem = f: lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forEachSystem (
        pkgs:
        let
          jig = pkgs.rustPlatform.buildRustPackage {
            pname = "jig";
            version = (lib.importTOML ./crates/jig-cli/Cargo.toml).package.version;

            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;

            nativeBuildInputs = [ pkgs.makeWrapper ];

            # `kube_reactor_tests` builds a client that never sends a request, but constructing one
            # still loads the system root store, and the sandbox has no `/etc/ssl`. Build-time only:
            # at runtime jig must trust whatever the machine trusts, which may include a private CA
            # the cluster is signed by.
            env.SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";

            # jig runs bash, kubectl and helm as commands rather than linking them, so without this
            # a `nix run` on a machine that has none of them fails at the first step. Suffixed
            # rather than prefixed: a suite is written against whichever kubectl and helm the
            # cluster wants, and those are the ones already on the caller's PATH.
            postInstall = ''
              wrapProgram $out/bin/jig \
                --suffix PATH : ${
                  lib.makeBinPath (
                    with pkgs;
                    [
                      bash
                      kubectl
                      kubernetes-helm
                    ]
                  )
                }
            '';

            meta = {
              description = "A Kubernetes integration test runner";
              homepage = "https://github.com/stackabletech/jig";
              license = lib.licenses.asl20;
              mainProgram = "jig";
            };
          };
        in
        {
          inherit jig;
          default = jig;
        }
      );

      devShells = forEachSystem (pkgs: {
        default = pkgs.mkShell {
          # rustup, not a nixpkgs toolchain: `rust-toolchain.toml` decides the version, and the
          # formatting hook needs a second, nightly one that no shell definition should duplicate.
          packages = with pkgs; [
            rustup
            prek
            kubectl
            kubernetes-helm
          ];
        };
      });
    };
}
