# For non-flake users: `nix-build` produces the jig package. Flake users get the same thing from
# `nix build .#jig`. Both resolve to packages.default in flake.nix; flake-compat evaluates that
# flake here, reusing the nixpkgs pin in flake.lock so the two paths cannot drift.
(import (
  let
    lock = builtins.fromJSON (builtins.readFile ./flake.lock);
    fc = lock.nodes.flake-compat.locked;
  in
  fetchTarball {
    url = "https://github.com/${fc.owner}/${fc.repo}/archive/${fc.rev}.tar.gz";
    sha256 = fc.narHash;
  }
) { src = ./.; }).defaultNix.packages.${builtins.currentSystem}.default
