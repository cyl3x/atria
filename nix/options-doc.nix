# The NixOS and home-manager options as Markdown, and the check that the committed copies match.
{ pkgs, self, nixpkgs, home-manager }:
let
  inherit (pkgs) lib;
  inherit (pkgs.stdenv.hostPlatform) system;

  nixos = (nixpkgs.lib.nixosSystem {
    modules = [
      self.nixosModules.default
      { nixpkgs.hostPlatform = system; system.stateVersion = lib.trivial.release; }
    ];
  }).options;

  homeManager = (home-manager.lib.homeManagerConfiguration {
    inherit pkgs;
    modules = [
      self.homeModules.default
      { home = { username = "user"; homeDirectory = "/home/user"; stateVersion = "25.11"; }; }
    ];
  }).options;

  # a function module declares from the flake's file, and a store path would change the page with every commit
  render = file: options: (pkgs.nixosOptionsDoc {
    options = { programs.atria = options.programs.atria; };
    transformOptions = option: option // { declarations = [ { name = file; url = "../../../${file}"; } ]; };
    warningsAreErrors = true;
  }).optionsCommonMark;

  package = pkgs.runCommand "atria-options-doc" { meta.description = "The option pages of the NixOS and home-manager modules"; } ''
    mkdir $out
    cp ${render "nix/nixos.nix" nixos} $out/nixos-options.md
    cp ${render "nix/home-manager.nix" homeManager} $out/home-manager-options.md
  '';

  committed = ../docs/guide/reference;
in
{
  inherit package;

  # the pages render without warnings (the package builds), and match the committed copies once the guide holds them
  check = pkgs.runCommand "atria-options-doc-check" { } ''
    ${lib.optionalString (builtins.pathExists committed) ''
      for page in nixos-options.md home-manager-options.md; do
        diff ${package}/$page ${committed}/$page || {
          echo "docs/guide/reference/$page is out of date: tools/update-reference.sh --options rewrites it" >&2
          exit 1
        }
      done
    ''}
    test -s ${package}/nixos-options.md
    touch $out
  '';
}
