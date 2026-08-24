# For non-flake users: `nix-shell` gives the dev shell. Flake users get the same thing from
# `nix develop`. Both resolve to devShells.default in flake.nix; flake-compat evaluates that flake
# here, reusing the nixpkgs pin in flake.lock so the two paths cannot drift.
(import (
  let
    lock = builtins.fromJSON (builtins.readFile ./flake.lock);
    fc = lock.nodes.flake-compat.locked;
  in
  fetchTarball {
    url = "https://github.com/${fc.owner}/${fc.repo}/archive/${fc.rev}.tar.gz";
    sha256 = fc.narHash;
  }
) { src = ./.; }).shellNix.devShells.${builtins.currentSystem}.default
