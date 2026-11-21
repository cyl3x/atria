# The `settings` option both modules share: free-form TOML.
{ lib, pkgs }:
let
  toml = pkgs.formats.toml { };
in
{
  inherit (toml) type;

  # the settings.toml for `settings`, or null when nothing is set
  file = settings: if settings == { } then null else toml.generate "atria-settings.toml" settings;

  # the `atria.lock` table of a set of methods ({ label, passive, pamService }); a key left at its default stays out, so the runtime's own
  # defaults (the label, the service name) are the only ones
  lock = methods: {
    atria.lock.methods = lib.mapAttrs (_: method: lib.filterAttrs (_: value: value != null && value != false) {
      inherit (method) label passive;
      pam-service = method.pamService or null;
    }) methods;
  };
}
