{
  description = "atria: a desktop shell framework for Wayland compositors, in Rust and Slint";

  inputs = {
    # the current channel: it builds no Rust. It relinks `packages.<system>.atria` and runs the forward checks (the baseline build against
    # the current libraries and compositors); Rust itself comes from rust-toolchain.toml
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # the forward checks' modules; consumers can point it at their own with follows
    home-manager = {
      url = "github:nix-community/home-manager";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # the oldest NixOS release atria supports: it builds everything (a binary runs on its glibc or newer) and is never what a user follows
    nixpkgs-baseline.url = "github:NixOS/nixpkgs/nixos-26.05";
    # the home-manager release of that NixOS release
    home-manager-baseline = {
      url = "github:nix-community/home-manager/release-26.05";
      inputs.nixpkgs.follows = "nixpkgs-baseline";
    };
  };

  outputs = { self, nixpkgs, crane, rust-overlay, home-manager, nixpkgs-baseline, home-manager-baseline }: let
    inherit (nixpkgs) lib;

    # every build is on the baseline; the same Rust when a consumer pins nixpkgs to a release
    forEachSystem = f: lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (system:
      f (import nixpkgs-baseline { inherit system; overlays = [ rust-overlay.overlays.default ]; }));

    build = pkgs: let
      current = import nixpkgs { inherit (pkgs.stdenv.hostPlatform) system; };
      craneLib = (crane.mkLib pkgs).overrideToolchain
        (p: p.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml);

      # the editor tools must understand what atria's Slint (Cargo.toml) compiles; nixpkgs lags behind
      slintTool = pkg: srcHash: vendorHash: pkg.overrideAttrs (final: _: {
        version = "1.19.0";
        src = pkgs.fetchCrate { inherit (final) pname version; hash = srcHash; };
        cargoDeps = pkgs.rustPlatform.fetchCargoVendor { inherit (final) pname version src; hash = vendorHash; };
      });

      # vendor/<crate>/ is not in the repository: generated from the pinned .crate files by the script developers run (docs/decisions/0005-vendored-patch-series.md)
      vendorPins = (lib.importTOML ./vendor/crates.toml);
      vendorTools = lib.fileset.toSource {
        root = ./.;
        fileset = lib.fileset.unions [ ./tools/vendor.sh ./vendor/crates.toml ./vendor/patches ];
      };
      vendorSrc = pkgs.runCommand "atria-vendor" { nativeBuildInputs = [ pkgs.git ]; } ''
        mkdir crates
        ${lib.concatStringsSep "\n" (lib.mapAttrsToList (name: pin: "cp ${pkgs.fetchurl {
          name = "${name}-${pin.version}.crate";
          url = "https://static.crates.io/crates/${name}/${name}-${pin.version}.crate";
          inherit (pin) sha256;
        }} crates/${name}-${pin.version}.crate") vendorPins)}
        bash ${vendorTools}/tools/vendor.sh refresh --from crates --out $out
      '';

      # what cargo and clippy read: manifests, sources, .slint files, build scripts, tool configs; the tests that compare docs with the code are `#[ignore]`d, so docs stay out and an edit to them rebuilds nothing
      sourceFiles = [
        ./Cargo.toml
        ./Cargo.lock
        ./clippy.toml
        ./rustfmt.toml
        ./rust-toolchain.toml
        ./crates
        # the examples and the test configs, which the tests compile
        ./examples
        ./tests
      ];
      src = lib.fileset.toSource {
        root = ./.;
        fileset = lib.fileset.unions sourceFiles;
      };
      # the docs check also reads the guide and the generated pages
      # the whole tree: the Markdown check resolves every repository path the docs name
      docsSrc = lib.fileset.toSource {
        root = ./.;
        fileset = ./.;
      };

      # the project's sources are GPL-3.0-or-later; examples/ is MIT, but the package links them into GPL binaries
      packageMeta = {
        homepage = "https://github.com/cyl3x/atria";
        license = lib.licenses.gpl3Plus;
        platforms = lib.platforms.linux;
      };

      # the lockfile is read from the repository, not from a derivation: no import from derivation at evaluation
      cargoVendorDir = craneLib.vendorCargoDeps { cargoLock = ./Cargo.lock; };

      # the generated vendored crates join every tree cargo runs in, at unpack time; the series itself is not part of it, so editing a
      # patch's message rebuilds nothing, only what the series produces
      withVendoredCrates = ''
        mkdir -p $sourceRoot/vendor
        cp -r --no-preserve=mode ${vendorSrc}/. $sourceRoot/vendor/
      '';

      commonArgs = {
        inherit src cargoVendorDir;
        postUnpack = withVendoredCrates;
        # the root manifest is a virtual workspace, crane would name everything "cargo-package"
        pname = "atria";
        inherit ((lib.importTOML ./Cargo.toml).workspace.package) version;
        strictDeps = true;
        # bindgenHook: pipewire-sys and libspa-sys generate their bindings with libclang
        nativeBuildInputs = [ pkgs.pkg-config pkgs.rustPlatform.bindgenHook ];
        buildInputs = with pkgs; [ wayland libxkbcommon libGL fontconfig pipewire pam ];
        # the hook's BINDGEN_EXTRA_CLANG_ARGS carries a -frandom-seed that differs per derivation; cargo sees a changed variable and compiles
        # bindgen, the PipeWire crates and everything above them again in each derivation that inherits another's artifacts
        preConfigure = ''
          BINDGEN_EXTRA_CLANG_ARGS=$(printf '%s' "$BINDGEN_EXTRA_CLANG_ARGS" | sed -E 's/-frandom-seed=[^ ]+//')
          export BINDGEN_EXTRA_CLANG_ARGS
        '';
      };

      # the integration-test binaries the e2e check runs, as "crate:test"; tools/check-e2e-tests.py fails when a test marked
      # `end-to-end:` is not listed. The first group runs before `headless fakes`, which would show the tray test the fakes' tray
      # items; the lock test adds and removes outputs, so it is last (the runner's phases, crates/testing/runner/src/suites.rs, keep that
      # order, and a unit test there checks this list against its default suites)
      e2eTests = {
        withoutFakes = [ "atria-tray:headless" ];
        withFakes = [
          "atria:e2e"
          "atria-headless:headless"
          "atria-sway:headless"
          "atria-protocols:headless"
          "atria-protocols:gamma"
          "atria-audio:headless"
          "atria-notifications:headless"
          "custom-service:headless"
          "lock-shell:headless"
        ];
      };

      # crane's dummy sources empty the vendored crates too, and Slint's own crate needs the real femtovg renderer
      dummySrc = craneLib.mkDummySrc {
        inherit src;
        extraDummyScript = ''
          rm -rf $out/vendor
          mkdir $out/vendor
          cp -r --no-preserve=mode ${vendorSrc}/. $out/vendor/
        '';
      };

      # built once, shared by the package, clippy and the features check
      cargoArtifacts = craneLib.buildDepsOnly (commonArgs // { inherit dummySrc; });

      # what tests and e2e need beyond the build; pkg-config's search path is an input of the PipeWire crates' build scripts, so a different
      # list in another derivation compiles them and everything above them again
      # util-linux's binaries only (setsid, for the lock helper's test of a child in a session of its own): its libraries'
      # pkg-config files would change what the build finds
      testTools = with pkgs; [ dbus libnotify systemd jq gnupg wl-clipboard util-linux.bin ];
      # the lock helper's tests write PAM stacks that name Linux-PAM's modules by path; a variable, since a tool in nativeBuildInputs is not on pkg-config's path
      pamModules = "${pkgs.pam}/lib/security";

      # tests and the e2e check run no-LTO code: thin LTO links each test binary over the whole graph; the package and the benchmark stay release
      testProfile = { CARGO_PROFILE = "release-quick"; };
      testDeps = craneLib.buildDepsOnly (commonArgs // testProfile // { inherit dummySrc; pnameSuffix = "-test-deps"; });

      # the workspace's own crates and every test binary, compiled once for the tests and the e2e check, which add no compile work of their own
      workspaceArtifacts = craneLib.mkCargoDerivation (commonArgs // testProfile // {
        cargoArtifacts = testDeps;
        nativeBuildInputs = commonArgs.nativeBuildInputs ++ testTools;
        pnameSuffix = "-workspace";
        buildPhaseCargoCommand = "cargoWithProfile test --locked --workspace --no-run";
        # as the package, so the registry test finds a real file; the compositor crate compiles the path in
        ATRIA_XKB_CONFIG_ROOT = "${pkgs.xkeyboard_config}/share/X11/xkb";
      });

      # built once on the baseline release; `shipped` is what users get, linked to this nixpkgs's libraries (nix/relink.nix)
      unwrapped = craneLib.buildPackage (commonArgs // {
        inherit cargoArtifacts;
        pname = "atria-unwrapped";
        # the workspace also holds the headless session's tools, which aren't part of the package
        # atria, atria-lock-auth and pinentry-atria
        cargoExtraArgs = "--locked -p atria";
        # compiled into the compositor crate; the relink writes the system's xkeyboard-config over it
        ATRIA_XKB_CONFIG_ROOT = import ./nix/xkb-root-placeholder.nix lib;
        # the tests run in checks.tests
        doCheck = false;
        # the library's files, for editors resolving `@atria` in configs: written by the binary, since
        # `lib.slint` and `lists.slint` exist only in it
        postInstall = ''
          $out/bin/atria docs --library $out/share/atria/ui
          ${lib.optionalString (builtins.pathExists ./docs/guide) ''
            # the guide and its reference, version-matched, for readers and the AI skill
            mkdir -p $out/share/doc/atria
            cp -r --no-preserve=mode ${./docs/guide} $out/share/doc/atria/guide
          ''}
          # the example configs (the greeter module's default is one)
          mkdir -p $out/share/atria/examples
          for example in greeter cytria gnotria noctria features; do
            cp -r --no-preserve=mode ${./examples}/$example $out/share/atria/examples/$example
          done
          ${lib.optionalString (builtins.pathExists ./examples/LICENSE) "cp ${./examples/LICENSE} $out/share/atria/examples/LICENSE"}
        '';
        meta = packageMeta // {
          description = "A desktop shell framework for Wayland: shells written in Slint, backed by system services";
          mainProgram = "atria";
        };
      });

      # the headless session's tools
      tool = crate: dir: program: let
        # the crate's own files over everyone else's stubs, so another crate's change leaves it alone
        toolSrc = pkgs.runCommand "${crate}-src" { } ''
          cp -r --no-preserve=mode ${dummySrc} $out
          # the stubs' manifest drops what members inherit from the workspace (lints)
          cp --no-preserve=mode ${./Cargo.toml} $out/Cargo.toml
          rm -rf $out/crates/${dir}
          cp -r --no-preserve=mode ${./crates + "/${dir}"} $out/crates/${dir}
        '';
        args = commonArgs // {
          pname = crate;
          src = toolSrc;
          cargoExtraArgs = "--locked -p ${crate}";
        };
      in craneLib.buildPackage (args // {
        # its own small dependency build: the dev shell would otherwise wait for Slint's
        cargoArtifacts = craneLib.buildDepsOnly (args // { inherit dummySrc; });
        doCheck = false;
        meta = packageMeta // {
          description = "${crate}, a tool of atria's headless test session";
          mainProgram = program;
        };
      });
      # the test shell of examples/lock-shell, its fake polkit helper and the keyboard thief, with the lock helper that reads its PAM stacks from a test directory (the shell starts it from beside itself): a known lock password and helper, so they stay out of `packages` and the modules
      lockShell = craneLib.buildPackage (commonArgs // {
        inherit cargoArtifacts;
        pname = "lock-shell";
        # the plain feature name: atria-lock-pam is its own dev-dependency, so `atria-lock-pam/test-confdir` would name that
        # dependency's feature, which a build without tests leaves off, and cargo would skip the helper's required-features bin
        cargoExtraArgs = "--locked -p lock-shell -p atria-lock-pam --features test-confdir";
        nativeBuildInputs = commonArgs.nativeBuildInputs ++ [ pkgs.makeWrapper ];
        # outside the dev shell no pkg-config path names Linux-PAM, whose modules the shell's stacks load
        postInstall = ''
          wrapProgram $out/bin/lock-shell --set-default ATRIA_TEST_PAM_MODULES ${pamModules}
        '';
        doCheck = false;
        meta = packageMeta // {
          description = "The atria runtime with a fixed lock password and a fake polkit helper, for walks in the headless session";
          mainProgram = "lock-shell";
        };
      });
      # the binary relinked to a channel's libraries: the baseline's for the checks, the current channel's for the package and the forward checks
      relinkTo = channel: channel.callPackage ./nix/relink.nix { inherit unwrapped; };
      shipped = relinkTo pkgs;
      shippedCurrent = relinkTo current;
      pinentry = import ./nix/pinentry.nix { inherit pkgs; } { atria = shipped; };
      pinentryCurrent = import ./nix/pinentry.nix { pkgs = current; } { atria = shippedCurrent; };
      headless-input = tool "atria-headless-input" "testing/headless-input" "headless-input";
      headless-fakes = tool "atria-headless-fakes" "testing/headless-fakes" "headless-fakes";

      headless-command = tool "atria-headless" "testing/headless" "headless";

      # what a session needs on the path: its compositor, the audio server, the screenshot tool, the view and the input and fake services;
      # the forward checks take the compositor and the rest from the current channel
      sessionToolsOf = channel: [ headless-input headless-fakes ] ++ (with channel; [ sway-unwrapped pipewire grim wayvnc ]);
      sessionTools = sessionToolsOf pkgs;

      headlessOf = channel: channel.writeShellApplication {
        name = "headless";
        # git finds the checkout, dbus-send is the bench's, bash, coreutils and util-linux are what the Hyprland sandbox's scripts run
        runtimeInputs = sessionToolsOf channel ++ (with channel; [ git dbus bash coreutils util-linux ]);
        meta = packageMeta // {
          description = "The private test session of atria: a headless sway with fake services";
          mainProgram = "headless";
        };
        # an atria checkout runs its own build, not the copy packaged when the dev shell was evaluated; any other git tree must not
        text = ''
          if root=$(git rev-parse --show-toplevel 2>/dev/null) && [ -d "$root/crates/testing/headless" ]; then
            exec cargo run -q --manifest-path "$root/Cargo.toml" -p atria-headless -- "$@"
          fi
          exec ${headless-command}/bin/headless "$@"
        '';
      };
      headless = headlessOf pkgs;
      headlessCurrent = headlessOf current;

      # the example shell in the headless session, inside the build sandbox (docs/testing.md), on a channel's libraries and compositor
      endToEnd = channel: shippedAtria: headlessCommand: channel.runCommand "atria-end-to-end" {
        nativeBuildInputs = [ headlessCommand shippedAtria channel.gnugrep ];
        # the sandbox has no /run/opengl-driver: Mesa's software EGL, named directly
        __EGL_VENDOR_LIBRARY_FILENAMES = "${channel.mesa}/share/glvnd/egl_vendor.d/50_mesa.json";
        FONTCONFIG_FILE = channel.makeFontsConf { fontDirectories = [ channel.dejavu_fonts ]; };
      } ''
        export HOME=$TMPDIR XDG_RUNTIME_DIR=$TMPDIR/runtime
        mkdir -m 700 "$XDG_RUNTIME_DIR"
        headless start
        # without logind the shell's session and polkit services log errors and retry
        headless fakes
        headless measure --idle 5 atria --config ${./tests/e2e-shell} | tee report
        log=$XDG_RUNTIME_DIR/atria-headless/default/log/measure.log
        headless stop
        grep -q "idle 5 s: 0 wakeups" report || { echo "wakeups while idle"; exit 1; }
        # the sandbox has no PAM service for the lock, which the example shell's Lock reports as an error
        if grep -E " ERROR " "$log" | grep -v "imports Lock, but nothing can authenticate the user"; then echo "errors in the log"; exit 1; fi
        cp report "$out"
      '';
      # slint-lsp and slint-viewer at the vendored Slint's version, which the binary cache doesn't have
      slintLsp = slintTool pkgs.slint-lsp "sha256-6KOlnDcaurRsXdQmgcyjLPyDMFpe+D1CgJPyFtiKb78=" "sha256-x+DrL82HT6r2uubapJE3Yig6tcgRexzI0HtNI3az++w=";
      slintViewer = slintTool pkgs.slint-viewer "sha256-1oazE2WEuEgRr6tJVBy89VqPc3A0jZ+qCYdtgx+NCwg=" "sha256-UyYmXHejolkBuN9Q5pxyvfBCuaqkq3wSq19JMhrXlxA=";
      # mold links dev builds; package builds keep the default linker
      devShell = (craneLib.devShell.override {
        mkShell = pkgs.mkShell.override { stdenv = pkgs.stdenvAdapters.useMoldLinker pkgs.clangStdenv; };
      }) {
        inputsFrom = [ unwrapped ];
        # the tools the tests start themselves, for a test run outside `headless run`, as programs only: a
        # package's headers would go into every compiler call (NIX_CFLAGS_COMPILE), and the compositors' and
        # Qt tools' pass the kernel's limit on one argument
        packages = [ (pkgs.buildEnv {
          name = "atria-dev-tools";
          pathsToLink = [ "/bin" "/share" ];
          paths = testTools ++ (with pkgs; [
            headless
            sway-unwrapped
            # the second compositor of the headless session (docs/testing.md, "Hyprland")
            hyprland
            niri
            labwc
            # `headless watch`
            wayvnc
            slintLsp
            slintViewer
            cargo-deny
            cargo-machete
            # who allocates (docs/performance.md, "Tools")
            heaptrack
            # the justfile's commands, and the shell-script check `just all` runs
            just
            shellcheck
            # the README media (cargo run -p atria-e2e --example media)
            ffmpeg
            foot
            swaybg
            # the icons of the media run, set in examples' media.toml
            papirus-icon-theme
          ]);
        }) ];
        RUSTFLAGS = "-C link-arg=-fuse-ld=mold";
        ATRIA_TEST_PAM_MODULES = pamModules;
      };

      # the dev shell with the environment the Nix `tests`, `docs` and `e2e` checks run in, for the pull requests' cargo jobs (tools/ci-cargo.sh)
      ciShell = devShell.overrideAttrs (old: {
        __EGL_VENDOR_LIBRARY_FILENAMES = "${pkgs.mesa}/share/glvnd/egl_vendor.d/50_mesa.json";
        FONTCONFIG_FILE = pkgs.makeFontsConf { fontDirectories = [ pkgs.dejavu_fonts ]; };
        LP_NUM_THREADS = "4";
        MALLOC_ARENA_MAX = "2";
        LIBGL_ALWAYS_SOFTWARE = "1";
        TZDIR = "${pkgs.tzdata}/share/zoneinfo";
        ATRIA_TEST_TRAY_INDICATOR = import ./crates/services/tray/tests/indicator.nix { inherit pkgs; };
        ATRIA_TEST_TIMING = "report";
        ATRIA_TEST_TIMEOUT_MS = "30000";
        ATRIA_XKB_CONFIG_ROOT = "${pkgs.xkeyboard_config}/share/X11/xkb";
        # the session's screenshot tool, which the Nix check takes from sessionTools
        nativeBuildInputs = old.nativeBuildInputs ++ [ pkgs.grim ];
      });
    in {
      inherit unwrapped shipped shippedCurrent headless headlessCurrent pinentry pinentryCurrent cargoArtifacts testDeps workspaceArtifacts lockShell devShell ciShell;

      # what every check builds first, and the dev shell's slint tools, which take an hour to build from source
      ciDeps = pkgs.linkFarm "atria-ci-deps" { inherit cargoArtifacts testDeps headless slintLsp slintViewer ciShell; };
      # CI keys its store cache on this derivation, which only manifests, the lock files, the build setup, the slint tools and the cargo jobs' shell change
      ciKey = pkgs.linkFarm "atria-ci-key" { inherit cargoArtifacts slintLsp slintViewer ciShell; };

      checks = {
        # the package's build runs shellcheck; the second is the binary it links
        atria = pkgs.linkFarm "atria-packages" { atria = shipped; atria-unwrapped = unwrapped; };
        headless-command = headless;

        # cargo's build scripts call `cc` and `clang` in the dev shell, with every input's headers in the flags
        dev-shell = devShell.overrideAttrs (_: {
          phases = [ "buildPhase" ];
          buildPhase = ''
            printf 'int main(void) { return 0; }\n' > t.c
            cc -c t.c
            clang -c t.c
            touch $out
          '';
        });

        # the crate and its tests: the library the kit and the runner use, and the command
        headless = craneLib.cargoTest (commonArgs // testProfile // {
          cargoArtifacts = workspaceArtifacts;
          pnameSuffix = "-headless";
          cargoTestExtraArgs = "-p atria-headless";
          nativeBuildInputs = commonArgs.nativeBuildInputs ++ testTools;
        });

        # with no shell running the wrapped program refuses as cancelled; it holds a passphrase, so it links only libc
        pinentry = pkgs.runCommand "atria-pinentry-check" { nativeBuildInputs = [ pkgs.patchelf ]; } ''
          export XDG_RUNTIME_DIR=$TMPDIR
          printf 'GETPIN\nBYE\n' | ${pkgs.lib.getExe pinentry} | tee out
          grep -q '^ERR 83886179 ' out
          for library in $(patchelf --print-needed ${shipped}/bin/pinentry-atria); do
            case $library in
              libc.so.*|libm.so.*|libgcc_s.so.*|libpthread.so.*|libdl.so.*|librt.so.*|ld-linux*|ld64.so.*) ;;
              *) echo "pinentry-atria links $library" >&2; exit 1 ;;
            esac
          done
          touch $out
        '';
        # only the lock's helper loads PAM, so a module that crashes fails one attempt, not the shell; it links nothing else of ours
        lock-auth = pkgs.runCommand "atria-lock-auth-check" { nativeBuildInputs = [ pkgs.patchelf ]; } ''
          for library in $(patchelf --print-needed ${shipped}/bin/atria-lock-auth); do
            case $library in
              libc.so.*|libm.so.*|libgcc_s.so.*|libpam.so.*|libpthread.so.*|libdl.so.*|librt.so.*|ld-linux*|ld64.so.*) ;;
              *) echo "atria-lock-auth links $library" >&2; exit 1 ;;
            esac
          done
          patchelf --print-needed ${shipped}/bin/atria-lock-auth | grep -q '^libpam\.so'
          if patchelf --print-needed ${shipped}/bin/atria | grep -q '^libpam\.so'; then
            echo "atria links libpam" >&2; exit 1
          fi
          # the sandbox has no PAM service and no password on stdin: the helper refuses and never accepts
          status=0
          ${shipped}/bin/atria-lock-auth --method atria-lock < /dev/null || status=$?
          test "$status" != 0
          touch $out
        '';
        clippy = craneLib.cargoClippy (commonArgs // {
          inherit cargoArtifacts;
          cargoClippyExtraArgs = "--all-targets -- --deny warnings";
          # as the package, so the registry test finds a real file
          ATRIA_XKB_CONFIG_ROOT = "${pkgs.xkeyboard_config}/share/X11/xkb";
        });
        tests = craneLib.cargoTest (commonArgs // testProfile // {
          cargoArtifacts = workspaceArtifacts;
          # the backlight tests run a fake logind on a dbus-daemon of their own
          nativeBuildInputs = commonArgs.nativeBuildInputs ++ testTools;
          # the clock's tests name zones, and the sandbox has no /etc/zoneinfo
          TZDIR = "${pkgs.tzdata}/share/zoneinfo";
          ATRIA_TEST_PAM_MODULES = pamModules;
          # as the package, so the registry test finds a real file
          ATRIA_XKB_CONFIG_ROOT = "${pkgs.xkeyboard_config}/share/X11/xkb";
        });
        # the pages the tests compare with the code (they read docs/, so they are `#[ignore]`d in `tests`), and the guide's snippets through the built binary
        docs = craneLib.mkCargoDerivation (commonArgs // testProfile // {
          src = docsSrc;
          cargoArtifacts = workspaceArtifacts;
          nativeBuildInputs = commonArgs.nativeBuildInputs ++ testTools ++ [ pkgs.python3 ];
          pnameSuffix = "-docs";
          # as the package, so the registry test finds a real file
          ATRIA_XKB_CONFIG_ROOT = "${pkgs.xkeyboard_config}/share/X11/xkb";
          buildPhaseCargoCommand = ''
            bash tools/ci-cargo.sh docs-tests
            python3 -I tools/check-docs.py --atria ${shipped}/bin/atria
          '';
          installPhaseCommand = "mkdir -p $out";
          doInstallCargoArtifacts = false;
        });
        # the series applying to the pinned sources is the check of it (tools/vendor.sh refresh)
        vendor = vendorSrc;
        fmt = craneLib.cargoFmt { inherit src cargoVendorDir; postUnpack = withVendoredCrates; };

        # the builds that differ from the workspace's feature unification: the library without `cli`, and the two crates that depend on
        # it that way; every other check builds with `cli` on, which hides a gate a crate needs
        features = craneLib.mkCargoDerivation (commonArgs // {
          inherit cargoArtifacts;
          pnameSuffix = "-features";
          buildPhaseCargoCommand = ''
            cargo check --release --locked -p atria --lib --no-default-features
            cargo clippy --release --locked -p atria --lib --no-default-features -- --deny warnings
            cargo check --release --locked -p custom-service
            cargo check --release --locked -p lock-shell
          '';
          installPhaseCommand = "mkdir -p $out";
          doInstallCargoArtifacts = false;
        });

        end-to-end = endToEnd pkgs shipped headless;
        forward-end-to-end = endToEnd current shippedCurrent headlessCurrent;

        # the end-to-end tests (crates/testing/e2e) in a session of their own inside the sandbox; the timings only report
        e2e = craneLib.mkCargoDerivation (commonArgs // testProfile // {
          cargoArtifacts = workspaceArtifacts;
          pnameSuffix = "-e2e";
          # gpg for the pinentry test, notify-send for the notifications test, loginctl for the walks' lock through logind
          nativeBuildInputs = commonArgs.nativeBuildInputs ++ testTools;
          __EGL_VENDOR_LIBRARY_FILENAMES = "${pkgs.mesa}/share/glvnd/egl_vendor.d/50_mesa.json";
          FONTCONFIG_FILE = pkgs.makeFontsConf { fontDirectories = [ pkgs.dejavu_fonts ]; };
          # llvmpipe's threads and glibc's arenas follow the builder's cores, and so does the heap the tests read
          LP_NUM_THREADS = "4";
          MALLOC_ARENA_MAX = "2";
          # without it Mesa tries Zink first, whose Vulkan error (VK_ERROR_…) lands in the shell's log, which tests read for "ERROR"
          LIBGL_ALWAYS_SOFTWARE = "1";
          # the calculator's prelude names zones, and the sandbox has no /etc/zoneinfo
          TZDIR = "${pkgs.tzdata}/share/zoneinfo";
          # a real libayatana-appindicator item for the tray test
          ATRIA_TEST_TRAY_INDICATOR = import ./crates/services/tray/tests/indicator.nix { inherit pkgs; };
          # sandbox timings swing to double or more; a slow start must not fail a wait
          ATRIA_TEST_TIMING = "report";
          ATRIA_TEST_TIMEOUT_MS = "30000";
          # as the workspace build: the compositor crate compiles the path in
          ATRIA_XKB_CONFIG_ROOT = "${pkgs.xkeyboard_config}/share/X11/xkb";
          # built outside the session, which only runs the binaries; the workspace build is already done, so this compiles nothing
          buildPhaseCargoCommand = ''
            cargoWithProfile test --locked --workspace --no-run --message-format=json \
              | jq -r 'select(.reason == "compiler-artifact" and .profile.test and .target.kind == ["test"])
                  | [(.package_id | if test("#.*@") then sub(".*#"; "") | sub("@.*"; "") else sub("#.*"; "") | sub(".*/"; "") end), .target.name, .executable, (.manifest_path | sub("/Cargo.toml$"; ""))]
                  | @tsv' > e2e-bins.tsv
            wc -l e2e-bins.tsv
            # the runner that runs them
            cargoWithProfile build --locked -p atria-e2e-runner --message-format=json \
              | jq -r 'select(.reason == "compiler-artifact" and .target.name == "e2e-run") | .executable' > e2e-run.path
          '';
          doCheck = true;
          checkPhaseCargoCommand = ''
            export HOME=$TMPDIR XDG_RUNTIME_DIR=$TMPDIR/runtime
            mkdir -m 700 "$XDG_RUNTIME_DIR"
            # the runner starts its sessions itself: their tools are on the path, as a variable and not as inputs, which would change the build's pkg-config path (see testTools)
            export PATH=${pkgs.lib.makeBinPath sessionTools}:$PATH
            # a session renders in software, and four sessions together use under one core on average (docs/testing.md): two cores
            # each, at most four
            sessions=$(( NIX_BUILD_CORES / 2 ))
            if [ "$sessions" -lt 1 ]; then sessions=1; fi
            if [ "$sessions" -gt 4 ]; then sessions=4; fi
            # the tray's indicator is set, so nothing is skipped; a flaky test is listed in the report and passes
            # the evidence stays in the build directory, which `nix build --keep-failed` keeps (CI uploads it)
            status=0
            $(cat e2e-run.path) --bins e2e-bins.tsv --sessions "$sessions" \
              --artefacts "$TMPDIR/e2e-evidence" --report "$TMPDIR/e2e-report.json" || status=$?
            if [ "$status" -ne 0 ]; then
              # the last lines of the log, which Nix shows, name each failure and its evidence
              jq -r '.tests[] | select(.verdict == "failed") | "\(.suite)::\(.name)" as $test
                | .runs[].attempts[] | select(.ok | not)
                | "\($test): \(.note // "failed")  [\(.evidence // "no evidence")]"' "$TMPDIR/e2e-report.json" || true
              exit "$status"
            fi
          '';
          installPhaseCommand = ''cp "$TMPDIR/e2e-report.json" "$out"'';
          doInstallCargoArtifacts = false;
        });

        # the bench's gates (docs/testing.md, "Benchmark"); its tracked numbers print against the baseline
        bench = pkgs.runCommand "atria-bench" {
          nativeBuildInputs = [ headless shipped ];
          __EGL_VENDOR_LIBRARY_FILENAMES = "${pkgs.mesa}/share/glvnd/egl_vendor.d/50_mesa.json";
          FONTCONFIG_FILE = pkgs.makeFontsConf { fontDirectories = [ pkgs.dejavu_fonts ]; };
          # llvmpipe's threads and glibc's arenas follow the builder's cores, and so does the heap the gates read
          LP_NUM_THREADS = "4";
          MALLOC_ARENA_MAX = "2";
          # the dock config reaches the example through a symlink that doesn't survive being copied alone
          dock = pkgs.runCommand "atria-bench-dock" { } ''
            cp -r ${./tests/configs/bench} $out
            chmod -R u+w $out
            rm $out/example
            cp -r ${./tests/e2e-shell} $out/example
          '';
        } ''
          # Mesa finds its shader cache through XDG_CACHE_HOME or the passwd home (/homeless-shelter), never $HOME
          export HOME=$TMPDIR XDG_RUNTIME_DIR=$TMPDIR/runtime XDG_CACHE_HOME=$TMPDIR/cache
          mkdir -m 700 "$XDG_RUNTIME_DIR"
          headless bench --bin ${shipped}/bin/atria --shell ${./tests/e2e-shell} --dock "$dock" \
            --idle 50 --json report.json \
            --budgets ${./tests/bench/budgets.json} --baseline ${./tests/bench/baseline.json}
          mkdir $out
          cp report.json report.json.gates report.json.compare $out/
        '';
      };

    };
  in {
    packages = forEachSystem (pkgs: rec {
      inherit (build pkgs) headless;
      pinentry = (build pkgs).pinentryCurrent;
      atria-unwrapped = (build pkgs).unwrapped;
      atria = (build pkgs).shippedCurrent;
      default = atria;
    });

    # build tools for CI and iteration, kept out of `nix flake show`; `nix build .#ci-deps`, `.#fast-checks` and `.#options-doc` still resolve
    legacyPackages = forEachSystem (pkgs: let
      matrixOf = skipped: let
        # the forward checks run nightly (.github/workflows/nightly.yml); `atria`, the package, is a job of its own
        all = lib.filter (name: !lib.hasPrefix "forward-" name && name != "atria") (lib.attrNames self.checks.${pkgs.stdenv.hostPlatform.system});
        # each heavy build on a runner of its own: the workspace's test build (`headless`), the release dependencies (`features`)
        alone = [ "clippy" "tests" "e2e" "bench" "end-to-end" "modules" "greeter-vm" "lock-vm" "polkit-vm" "docs" "features" "headless" ];
        # the package's small checks, on one runner
        package = [ "config-check" "greeter-session" "lock-auth" "pinentry" ];
        # the checks whose build includes the package: they wait for the `atria` job and fetch it from the binary cache instead of
        # each building it; a check missing here still passes, building the package itself
        onPackage = [ "package" "bench" "end-to-end" "modules" "greeter-vm" "lock-vm" "polkit-vm" "docs" ];
        entries = map (name: { inherit name; checks = [ name ]; }) (lib.subtractLists skipped alone)
          ++ [ { name = "package"; checks = lib.subtractLists skipped package; } ]
          ++ [ { name = "rest"; checks = lib.subtractLists (alone ++ package ++ skipped) all; } ];
        waits = entry: lib.elem entry.name onPackage;
      in {
        free = lib.filter (entry: !waits entry) entries;
        onPackage = lib.filter waits entries;
      };
    in {
      ci-deps = (build pkgs).ciDeps;
      # `tools/update-reference.sh --options` builds it
      options-doc = (import ./nix/options-doc.nix { inherit pkgs self; nixpkgs = nixpkgs-baseline; home-manager = home-manager-baseline; }).package;
      # CI keys its store cache on depsDrv, and runs `matrix` on `main` and `pullRequestMatrix` on pull requests: the slow checks each get a runner, the package's small checks share one and every other check another, so a new check lands in CI by itself; `free` starts at once, `onPackage` after the package's job
      ci = {
        depsDrv = (build pkgs).ciKey.drvPath;
        matrix = matrixOf [];
        # pull requests run these with cargo in the dev shell (tools/ci-cargo.sh) from `main`'s cached target; its `tests` step covers `headless`
        pullRequestMatrix = matrixOf [ "clippy" "tests" "e2e" "docs" "headless" ];
      };
      # for the walks of docs/testing.md: `nix build .#legacyPackages.x86_64-linux.walks`, then `PATH=$PWD/result/bin:$PATH`
      lock-shell = (build pkgs).lockShell;
      walks = pkgs.symlinkJoin {
        name = "atria-walks";
        paths = [ (build pkgs).headless (build pkgs).lockShell ];
      };
      # the checks for iteration: no VM, e2e or bench
      fast-checks = pkgs.linkFarm "atria-fast-checks"
        (lib.genAttrs [ "fmt" "repo" "options-doc" "clippy" "tests" ] (name: self.checks.${pkgs.stdenv.hostPlatform.system}.${name}));
    });

    checks = forEachSystem (pkgs: let
      built = build pkgs;
      # the baseline build against the current channel's libraries, compositors and NixOS: the VM tests of the greeter and the lock, and the modules' evaluation
      forward = import ./nix/checks.nix {
        pkgs = import nixpkgs { inherit (pkgs.stdenv.hostPlatform) system; };
        inherit self nixpkgs home-manager;
        atria = built.shippedCurrent;
        headless = built.headlessCurrent;
      };
    in built.checks
      // import ./nix/checks.nix { inherit pkgs self; nixpkgs = nixpkgs-baseline; home-manager = home-manager-baseline; atria = built.shipped; inherit (built) headless; }
      // lib.mapAttrs' (name: check: lib.nameValuePair "forward-${name}" check) (lib.getAttrs [ "lock-vm" "greeter-vm" "modules-eval" ] forward)
      // {
        options-doc = (import ./nix/options-doc.nix { inherit pkgs self; nixpkgs = nixpkgs-baseline; home-manager = home-manager-baseline; }).check;
        repo = import ./nix/repo-check.nix { inherit pkgs self; };
      });

    homeModules.default = import ./nix/home-manager.nix self;
    nixosModules.default = import ./nix/nixos.nix self;

    devShells = forEachSystem (pkgs: {
      default = (build pkgs).devShell;
      ci = (build pkgs).ciShell;
    });
  };
}
