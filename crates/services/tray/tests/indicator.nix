{ flake ? null, pkgs ? flake.inputs.nixpkgs.legacyPackages.${builtins.currentSystem} }:
let
  python = pkgs.python3.withPackages (p: [ p.pygobject3 ]);
  # GI resolves AyatanaAppIndicator3's dependencies by name; nothing sets the path outside a wrapper
  typelibs = pkgs.lib.makeSearchPathOutput "out" "lib/girepository-1.0" (with pkgs; [
    gtk3 pango gdk-pixbuf at-spi2-core harfbuzz gobject-introspection glib libayatana-appindicator
  ]);
in
pkgs.writeShellScript "indicator" ''
  export GI_TYPELIB_PATH=${typelibs}
  exec ${python}/bin/python3 -I ${./indicator.py} "$@"
''
