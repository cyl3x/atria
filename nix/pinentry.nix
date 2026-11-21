# gpg-agent's `pinentry-program` takes a path and no arguments, so the fallback is baked into a wrapper
{ pkgs }:
{ atria, fallback ? null }:
pkgs.runCommand "pinentry-atria-${atria.version}" {
  nativeBuildInputs = [ pkgs.makeBinaryWrapper ];
  meta = {
    description = "A pinentry for gpg-agent that asks the running atria shell";
    mainProgram = "pinentry-atria";
    license = pkgs.lib.licenses.gpl3Plus;
    platforms = pkgs.lib.platforms.linux;
  };
} ''
  makeBinaryWrapper ${atria}/bin/pinentry-atria $out/bin/pinentry-atria \
    ${pkgs.lib.optionalString (fallback != null) "--set ATRIA_PINENTRY_FALLBACK ${pkgs.lib.getExe fallback}"}
''
