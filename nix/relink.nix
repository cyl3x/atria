# The baseline build's binaries, linked to the libraries of the nixpkgs that calls this: the system font cache, PAM modules and GPU
# driver load only into binaries that use the system's own glibc, fontconfig, linux-pam and libglvnd
{
  lib,
  stdenv,
  autoPatchelfHook,
  glibc,
  linux-pam,
  fontconfig,
  libglvnd,
  pipewire,
  wayland,
  libxkbcommon,
  xkeyboard-config,
  unwrapped,
}:
let
  placeholder = import ./xkb-root-placeholder.nix lib;
  root = "${xkeyboard-config}/share/X11/xkb";
  padding = lib.stringLength placeholder - lib.stringLength root;
in
assert lib.assertMsg (padding >= 0) "the xkb root is longer than its placeholder: ${root}";
stdenv.mkDerivation {
  pname = "atria";
  inherit (unwrapped) version meta;
  dontUnpack = true;
  nativeBuildInputs = [ autoPatchelfHook ];
  buildInputs = [ glibc linux-pam fontconfig libglvnd pipewire wayland libxkbcommon stdenv.cc.cc.lib ];
  installPhase = ''
    cp -a ${unwrapped} $out
    chmod -R u+w $out
    # padded with slashes, which a path ignores: the string's length is part of the binary
    for binary in $out/bin/*; do
      LC_ALL=C sed -i 's|${placeholder}|${root}${lib.concatStrings (lib.genList (_: "/") padding)}|g' "$binary"
    done
    grep -q '${root}' $out/bin/atria
    ! grep -rq '${placeholder}' $out/bin
  '';
}
