# What `atria-unwrapped` compiles in as its xkb registry's root, in the length of a store path: the relink writes the system's
# xkeyboard-config over it
lib: let
  prefix = "/atria-xkb-config-root-placeholder-";
in
prefix + lib.concatStrings (lib.genList (_: "x") (100 - lib.stringLength prefix))
