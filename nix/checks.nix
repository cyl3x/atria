# the checks on one channel: `pkgs` and `nixpkgs` are the baseline for the checks, the current channel for the forward checks
{ pkgs, self, nixpkgs, home-manager, atria, headless }:
let
  inherit (pkgs) lib;
  inherit (pkgs.stdenv.hostPlatform) system;

  # a nested table as a config's `Settings.theme` takes it, and every setting of the test configs
  theme = { accent = "#61afef"; radius = 4; };
  settings = lib.importTOML ../examples/features/settings/settings.toml;

  home = programs: home-manager.lib.homeManagerConfiguration {
    inherit pkgs;
    modules = [
      self.homeModules.default
      {
        home = {
          username = "test";
          homeDirectory = "/home/test";
          stateVersion = "25.11";
        };
        programs.atria = { enable = true; } // programs;
      }
    ];
  };

  managedArgs = {
    # without its own settings.toml, which the module writes instead
    configDir = lib.fileset.toSource {
      root = ../examples/features/settings;
      fileset = ../examples/features/settings/shell.slint;
    };
    settings = settings // { inherit theme; };
  };
  managed = home managedArgs;
  managedHot = home (managedArgs // { hotReload = true; });
  unmanaged = home { settings = { inherit theme; }; };
  unmanagedCold = home { settings = { inherit theme; }; hotReload = false; };
  typing = home { inputMethod = "touch"; };
  gpu = home { renderer = "gpu"; };
  gpuTyping = home { renderer = "gpu"; inputMethod = "touch"; };
  unit = h: h.config.systemd.user.services.atria;
  # home-manager keeps a unit's Exec lines as lists
  execStart = h: toString (unit h).Service.ExecStart;

  # the files of contrib/ that a manual install copies, which the modules must agree with
  contribFile = path: builtins.readFile (../contrib + "/${path}");
  contribLines = path: lib.filter (line: line != "" && !lib.hasPrefix "#" line) (lib.splitString "\n" (contribFile path));
  # an ini file as { section = { key = "value"; }; }, comments and blank lines dropped
  iniFile = path: (lib.foldl'
    (acc: line:
      if lib.hasPrefix "[" line then acc // { section = lib.removeSuffix "]" (lib.removePrefix "[" line); }
      else let
        parts = lib.splitString "=" line;
      in acc // { data = acc.data // { ${acc.section} = (acc.data.${acc.section} or { }) // { ${lib.head parts} = lib.concatStringsSep "=" (lib.tail parts); }; }; })
    { section = ""; data = { }; }
    (contribLines path)).data;
  # a home-manager unit as the same shape: scalars as text, lists joined by spaces, the options home-manager adds empty dropped, and the store path and the home directory as the contrib unit has them
  inContrib = lib.replaceStrings [ (lib.getExe atria) "/home/test" ] [ "/usr/bin/atria" "%h" ];
  asText = value: if lib.isList value then lib.concatStringsSep " " (map toString value) else toString value;
  # the reload trigger is a store path of the config, which the contrib unit can't have
  unitAsContrib = h: lib.mapAttrs
    (_: section: lib.filterAttrs (_: value: value != "") (lib.mapAttrs (_: value: inContrib (asText value)) section))
    ((unit h) // { Unit = removeAttrs (unit h).Unit [ "X-Reload-Triggers" ]; });

  nixosWith = programs: (nixpkgs.lib.nixosSystem {
    modules = [
      self.nixosModules.default
      {
        nixpkgs.hostPlatform = system;
        system.stateVersion = lib.trivial.release;
        programs.atria = { enable = true; } // programs;
      }
    ];
  }).config;
  nixos = nixosWith { };
  # every part on: a release's NixOS must take every option, and one the release lacks breaks the hosts on it
  nixosAllParts = (nixpkgs.lib.nixosSystem {
    modules = [
      self.nixosModules.default
      {
        nixpkgs.hostPlatform = system;
        system.stateVersion = nixpkgs.lib.trivial.release;
        boot.loader.grub.enable = false;
        fileSystems."/" = { device = "none"; fsType = "tmpfs"; };
        services.fprintd.enable = true;
        programs.atria = {
          enable = true; pad.enable = true; greeter.enable = true; screencastChooser.enable = true; pinentry.enable = true;
          lock.methods.fingerprint = { passive = true; pam.fprintAuth = true; };
        };
      }
    ];
  }).config;
  homeAllParts = home-manager.lib.homeManagerConfiguration {
    pkgs = import nixpkgs { inherit system; };
    modules = [
      self.homeModules.default
      {
        home = {
          username = "test";
          homeDirectory = "/home/test";
          stateVersion = "25.11";
        };
        programs.atria = { enable = true; pinentry.enable = true; notifications.activation.enable = true; inputMethod = "touch"; lock.methods.fingerprint.passive = true; } // managedArgs;
      }
    ];
  };
  # every part asked for, but not the module itself
  nixosOff = nixosWith { enable = false; pad.enable = true; greeter.enable = true; screencastChooser.enable = true; pinentry.enable = true; };
  nixosFull = nixosWith { pad.enable = true; greeter.enable = true; greeter.settings = { inherit theme; }; greeter.swayConfig = swayLine; };
  nixosGpuGreeter = nixosWith { greeter.enable = true; greeter.renderer = "gpu"; };
  # fprintd on: NixOS would then add the fingerprint to every PAM service; the fingerprint method asks for it in its own
  nixosLockFprintd = (nixpkgs.lib.nixosSystem {
    modules = [
      self.nixosModules.default
      {
        nixpkgs.hostPlatform = system;
        system.stateVersion = lib.trivial.release;
        programs.atria.enable = true;
        programs.atria.lock.methods.fingerprint = { label = "Fingerprint"; passive = true; pam.fprintAuth = true; };
        services.fprintd.enable = true;
      }
    ];
  }).config;
  # U2F, YubiKey, PKCS#11, OATH and fingerprint on system-wide: NixOS then adds each to every PAM service
  nixosLockFactors = (nixpkgs.lib.nixosSystem {
    modules = [
      self.nixosModules.default
      {
        nixpkgs.hostPlatform = system;
        system.stateVersion = lib.trivial.release;
        programs.atria.enable = true;
        programs.atria.lock.methods.key = { passive = true; pam.u2f.enable = true; };
        security.pam.u2f.enable = true;
        security.pam.yubico.enable = true;
        # the default client mode needs a Yubico API id to write its line; any id does here
        security.pam.yubico.id = "1";
        security.pam.p11.enable = true;
        security.pam.oath.enable = true;
        services.fprintd.enable = true;
      }
    ];
  }).config;
  lockStack = nixosLockFactors.security.pam.services.atria-lock.text;
  loginStack = nixosLockFactors.security.pam.services.login.text;
  # the auth section of a generated service: the account section always has pam_unix, so only this one tells the factors apart
  authSection = config: service: lib.head (lib.splitString "# Password management." (lib.last (lib.splitString "# Authentication management." config.security.pam.services.${service}.text)));
  authLines = config: service: lib.filter (lib.hasPrefix "auth ") (lib.splitString "\n" (authSection config service));
  keyAuth = authSection nixosLockFactors "atria-lock-key";
  fingerprintAuth = authSection nixosLockFprintd "atria-lock-fingerprint";
  # a passive method that asks for faillock, and the typed one that does
  nixosFaillock = (nixpkgs.lib.nixosSystem {
    modules = [
      self.nixosModules.default
      {
        nixpkgs.hostPlatform = system;
        system.stateVersion = lib.trivial.release;
        programs.atria.enable = true;
        programs.atria.lock.methods.fingerprint = { passive = true; pam = { fprintAuth = true; logFailures = true; }; };
        programs.atria.lock.methods.password.pam.logFailures = true;
      }
    ];
  }).config;
  # every method of the lock: the names the runtime derives from their ids
  nixosMethods = (nixpkgs.lib.nixosSystem {
    modules = [
      self.nixosModules.default
      {
        nixpkgs.hostPlatform = system;
        system.stateVersion = lib.trivial.release;
        programs.atria.enable = true;
        programs.atria.lock.methods = {
          fingerprint = { label = "Fingerprint"; passive = true; pam.fprintAuth = true; };
          face-id.passive = true;
        };
      }
    ];
  }).config;
  # a second typed method, a passive `password`, a stack without pam_deny and a method name the runtime rejects
  failingAssertions = modules: lib.filter (lib.hasInfix "atria") (map (a: a.message) (lib.filter (a: !a.assertion) (nixpkgs.lib.nixosSystem {
    modules = [
      self.nixosModules.default
      { nixpkgs.hostPlatform = system; system.stateVersion = lib.trivial.release; programs.atria.enable = true; }
      modules
    ];
  }).config.assertions));
  twoTyped = failingAssertions { programs.atria.lock.methods.pin = { }; };
  passivePassword = failingAssertions { programs.atria.lock.methods.password.passive = true; };
  badName = failingAssertions { programs.atria.lock.methods.Fingerprint.passive = true; };
  withoutDeny = failingAssertions { programs.atria.lock.methods.script = { passive = true; pam.rules.auth.deny.enable = false; }; };
  faillockRule = failingAssertions { programs.atria.lock.methods.script = { passive = true; pam.rules.auth.faillock = { enable = lib.mkForce true; order = 100; control = "required"; modulePath = "${pkgs.pam}/lib/security/pam_faillock.so"; }; }; };
  homeMethods = home { lock.methods = { password = { }; fingerprint = { label = "Fingerprint"; passive = true; }; face.pamService = "howdy-lock"; }; settings = { inherit theme; }; };
  nixosChooser = nixosWith { screencastChooser.enable = true; };
  # the greeter on, with more of the host's config
  nixosWithGreetd = host: (nixpkgs.lib.nixosSystem {
    modules = [
      self.nixosModules.default
      {
        nixpkgs.hostPlatform = system;
        system.stateVersion = lib.trivial.release;
        programs.atria = { enable = true; greeter.enable = true; };
      }
      host
    ];
  }).config;
  nixosPinentry = nixosWith { pinentry.enable = true; pinentry.fallback = pkgs.pinentry-curses; };
  homePinentry = home { pinentry.enable = true; pinentry.fallback = pkgs.pinentry-curses; };
  # gpg-agent on, so its unit is the module's to extend
  nixosPinentryAgent = (nixpkgs.lib.nixosSystem {
    modules = [
      self.nixosModules.default
      {
        nixpkgs.hostPlatform = system;
        system.stateVersion = lib.trivial.release;
        programs.gnupg.agent.enable = true;
        programs.atria = { enable = true; pinentry.enable = true; };
      }
    ];
  }).config;
  homePinentryAgent = (homePinentry.extendModules { modules = [{ services.gpg-agent.enable = true; }]; }).config;
  # the parts asked for, but not the module itself
  homeOff = home { enable = false; pinentry.enable = true; notifications.activation.enable = true; };
  swayLine = "output * scale 2";
  # the texts the greeter's files are built from: reading the built files would build the package before any check starts
  greeterScripts = nixosFull.programs.atria.greeter.scripts;
  greeterSwayConfig = greeterScripts.swayConfig.text;
  greeterSession = greeterScripts.session.text;
  inCompositor = greeterScripts.inCompositor.text;

  # a Wayland session that records which one started, in its user's home, and stays up
  testSession = id: name: pkgs.runCommand "atria-test-session-${id}"
    { passthru.providedSessions = [ id ]; }
    (let
      start = pkgs.writeShellScript id ''
        echo ${id} > "$HOME/session-started"
        exec ${pkgs.coreutils}/bin/sleep infinity
      '';
    in ''
      mkdir -p $out/share/wayland-sessions
      cat > $out/share/wayland-sessions/${id}.desktop <<EOF
      [Desktop Entry]
      Name=${name}
      Exec=${start}
      DesktopNames=${id}
      EOF
    '');

  atriaFiles = config: lib.filter (lib.hasPrefix "atria") (lib.attrNames config.xdg.configFile);

  expectations = {
    "a config directory is linked as one directory" = atriaFiles managed.config == [ "atria" ];
    "without a config directory, only settings.toml is linked" = atriaFiles unmanaged.config == [ "atria/settings.toml" ];
    "hotReload is off with a config directory and on without one" = !managed.config.programs.atria.hotReload && unmanaged.config.programs.atria.hotReload;
    "hotReload passes --hot to the shell" =
      !lib.hasInfix "--hot" (execStart managed) && lib.hasSuffix " --hot" (execStart managedHot)
      && lib.hasSuffix " --hot" (execStart unmanaged) && !lib.hasInfix "--hot" (execStart unmanagedCold);
    "the unit sets ATRIA_INPUT_METHOD only when programs.atria.inputMethod asks for it" =
      (unit unmanaged).Service.Environment or [ ] == [ ] && (unit typing).Service.Environment == [ "ATRIA_INPUT_METHOD=touch" ];
    "the unit sets ATRIA_RENDERER only when programs.atria.renderer is gpu" =
      (unit unmanaged).Service.Environment or [ ] == [ ] && (unit gpu).Service.Environment == [ "ATRIA_RENDERER=gpu" ]
      && (unit gpuTyping).Service.Environment == [ "ATRIA_INPUT_METHOD=touch" "ATRIA_RENDERER=gpu" ];
    "the unit reloads with msg reload" = lib.all (h: toString (unit h).Service.ExecReload == "${lib.getExe atria} msg reload") [ managed managedHot unmanaged unmanagedCold ];
    "a switch reloads when the assembled config changed" =
      lib.all (h: map toString (unit h).Unit.X-Reload-Triggers == [ (toString h.config.xdg.configFile.atria.source) ]) [ managed managedHot ];
    "without a config directory the settings file is the reload trigger" =
      lib.all (h: map toString (unit h).Unit.X-Reload-Triggers == [ (toString h.config.xdg.configFile."atria/settings.toml".source) ]) [ unmanaged unmanagedCold ];
    "the unit restarts quickly, backs off, and is never given up on" =
      lib.all (h: let u = unit h; in u.Service.RestartSec == "100ms" && u.Service.RestartSteps == 5 && u.Service.RestartMaxDelaySec == "10s" && u.Service.NotifyAccess == "main" && u.Unit.StartLimitIntervalSec == 0 && !(u.Service ? WatchdogSec)) [ managed unmanaged ];
    "the unit is the one contrib/systemd writes, but for its store paths and the reload trigger" =
      lib.all (h: unitAsContrib h == iniFile "systemd/atria.service") [ unmanaged managedHot ];
    "the pad rules are the file contrib/udev holds" =
      lib.any (p: p.name == "atria-pad-udev-rules" && (p.text or "") == contribFile "udev/70-atria-pad.rules") nixosFull.services.udev.packages;
    "the chooser setting is the one contrib/xdg-desktop-portal-wlr holds" =
      lib.mapAttrs (_: lib.replaceStrings [ (lib.getExe atria) ] [ "atria" ]) nixosChooser.xdg.portal.wlr.settings.screencast == (iniFile "xdg-desktop-portal-wlr/config").screencast;
    "the greeter's runtime line is the one contrib/greeter holds, but for its store paths" =
      let
        lines = lib.splitString "\n" inCompositor;
        line = lib.head (lib.filter (lib.hasInfix "systemd-cat") lines);
        configDir = lib.head (lib.splitString " " (lib.last (lib.splitString "--config " line)));
        contrib = contribLines "greeter/atria-greeter-in-compositor";
      in lib.replaceStrings [ (lib.getExe atria) configDir ] [ "atria" "/usr/share/atria/examples/greeter" ] line == lib.head (lib.filter (lib.hasInfix "systemd-cat") contrib)
      && lib.elem "swaymsg exit" lines && lib.elem "swaymsg exit" contrib;
    "the greeter's state directory is the one contrib/greeter holds" =
      lib.elem "export XDG_STATE_HOME=/var/lib/atria-greeter" (lib.splitString "\n" greeterSession)
      && lib.elem "export XDG_STATE_HOME=/var/lib/atria-greeter" (contribLines "greeter/atria-greeter");
    "a greeter whose runtime fails ends in greetd's text greeter, and one that handed over a session ends as it did" =
      let
        lines = lib.splitString "\n" greeterSession;
        agreety = lib.head (lib.filter (lib.hasInfix "agreety") lines);
        contrib = contribLines "greeter/atria-greeter";
      in lib.hasSuffix "/bin/agreety --cmd 'exec \"$SHELL\" -l'" agreety
      && lib.replaceStrings [ "${nixosFull.services.greetd.package}/bin/" ] [ "" ] agreety == lib.last contrib
      && lib.elem "if $handed_over; then exit 0; fi" lines && lib.elem "if $handed_over; then exit 0; fi" contrib
      && lib.hasInfix "&& touch \"$ATRIA_GREETER_RESULT/handed-over\"" inCompositor
      && !lib.hasInfix "exec sway" greeterSession;
    "the lock's PAM service doesn't wait for a fingerprint, though fprintd is on" =
      nixosLockFprintd.services.fprintd.enable && !nixosLockFprintd.security.pam.services.atria-lock.fprintAuth
      && nixosLockFprintd.security.pam.services.login.fprintAuth;
    # login holding each module shows the check can fail
    "the lock's PAM stack holds no factor that needs no password, though NixOS enables them system-wide" =
      lib.all (module: lib.hasInfix module loginStack && !lib.hasInfix module lockStack) [ "pam_u2f.so" "pam_yubico.so" "pam_p11.so" "pam_oath.so" "pam_fprintd.so" ]
      && lib.hasInfix "pam_unix.so" lockStack;
    "a method's PAM service exists with the method, and the password's is always there" =
      nixos.security.pam.services ? atria-lock && !(nixos.security.pam.services ? atria-lock-fingerprint)
      && nixosMethods.security.pam.services ? atria-lock && nixosMethods.security.pam.services ? atria-lock-fingerprint && nixosMethods.security.pam.services ? atria-lock-face-id;
    "a passive method's PAM stack follows its pam, asks for no password and ends in pam_deny, though fprintd is on" =
      lib.hasInfix "pam_fprintd.so" fingerprintAuth && !lib.hasInfix "pam_unix.so" fingerprintAuth
      && lib.hasInfix "pam_deny.so" (lib.last (authLines nixosLockFprintd "atria-lock-fingerprint"))
      && !nixosLockFprintd.security.pam.services.atria-lock.fprintAuth;
    "a method's PAM stack holds only what its pam asks for, though NixOS enables factors system-wide" =
      lib.all (module: !lib.hasInfix module keyAuth) [ "pam_yubico.so" "pam_p11.so" "pam_oath.so" "pam_unix.so" "pam_fprintd.so" ]
      && lib.hasInfix "pam_u2f.so" keyAuth;
    "every method's stack ends in pam_deny" =
      lib.all (config: lib.all (service: lib.hasInfix "pam_deny.so" (lib.last (authLines config service))) (lib.filter (lib.hasPrefix "atria-lock") (lib.attrNames config.security.pam.services)))
        [ nixos nixosLockFprintd nixosLockFactors nixosMethods ];
    "a passive stack has no pam_faillock, though pam asks for it, and the typed one has it when pam asks" =
      !lib.hasInfix "pam_faillock.so" nixosFaillock.security.pam.services.atria-lock-fingerprint.text
      && lib.hasInfix "pam_fprintd.so" nixosFaillock.security.pam.services.atria-lock-fingerprint.text
      && lib.hasInfix "pam_faillock.so" nixosFaillock.security.pam.services.atria-lock.text;
    "the methods are checked: a second typed method, a passive password, a bad name, a stack without pam_deny and a passive faillock rule each fail an assertion" =
      lib.any (lib.hasInfix "one method that is not passive") twoTyped && lib.any (lib.hasInfix "one method that is not passive") passivePassword
      && lib.any (lib.hasInfix "lowercase letters") badName
      && lib.any (lib.hasInfix "must end its auth stack in pam_deny") withoutDeny
      && lib.any (lib.hasInfix "must not contain pam_faillock") faillockRule
      && failingAssertions { } == [ ];
    "the methods reach settings.toml as the runtime reads them: names and flags, with the service left to its default" =
      nixosMethods.programs.atria.lock.settings == { atria.lock.methods = { password = { }; fingerprint = { label = "Fingerprint"; passive = true; }; face-id = { passive = true; }; }; };
    "the greeter's runtime line sets ATRIA_RENDERER only when greeter.renderer is gpu" =
      lib.hasInfix "ATRIA_RENDERER=gpu systemd-cat" nixosGpuGreeter.programs.atria.greeter.scripts.inCompositor.text
      && !lib.hasInfix "ATRIA_RENDERER" inCompositor;
    "the greeter's runtime doesn't watch its config" = !lib.hasInfix "--hot" inCompositor;
    "the NixOS module installs the package" = lib.elem atria nixos.environment.systemPackages;
    "the NixOS module without pad or greeter adds neither" = !nixos.services.greetd.enable && !lib.any (p: p.name == "atria-pad-udev-rules") nixos.services.udev.packages;
    "the pad rules are a udev package (not extraRules, which sort after 73-seat-late.rules)" = lib.any (p: p.name == "atria-pad-udev-rules") nixosFull.services.udev.packages;
"greeter.swayConfig reaches the greeter's sway config, before the runtime starts" = lib.hasInfix "${swayLine}\nexec " greeterSwayConfig;
    "the pinentry options make gpg-agent run pinentry-atria" =
      lib.getExe nixosPinentry.programs.gnupg.agent.pinentryPackage == "${nixosPinentry.programs.gnupg.agent.pinentryPackage}/bin/pinentry-atria"
      && lib.getExe homePinentry.config.services.gpg-agent.pinentry.package == "${homePinentry.config.services.gpg-agent.pinentry.package}/bin/pinentry-atria";
    "a pinentry change reloads the running gpg-agent" =
      nixosPinentryAgent.systemd.user.services.gpg-agent.reloadTriggers == [ nixosPinentryAgent.programs.gnupg.agent.pinentryPackage ]
      && lib.hasInfix "X-Reload-Triggers=" nixosPinentryAgent.systemd.user.units."gpg-agent.service".text
      && homePinentryAgent.systemd.user.services.gpg-agent.Unit.X-Reload-Triggers == [ "${homePinentryAgent.services.gpg-agent.pinentry.package}" ];
    "the chooser option sets xdpw's chooser_cmd to the shell's handler" = nixosChooser.xdg.portal.wlr.settings.screencast == { chooser_type = "simple"; chooser_cmd = "${lib.getExe atria} msg call screencast-chooser"; };
    "without the chooser option xdpw's settings stay empty" = nixos.xdg.portal.wlr.settings == { };
    "the greeter is greetd's default session" = nixosFull.services.greetd.enable && nixosFull.services.greetd.settings.default_session.command == lib.getExe greeterScripts.session;
    "the module turned off adds nothing, whatever parts are asked for" =
      !(nixosOff.security.pam.services ? atria-lock) && !nixosOff.services.greetd.enable
      && !lib.any (p: p.name == "atria-pad-udev-rules") nixosOff.services.udev.packages
      && nixosOff.xdg.portal.wlr.settings == { } && !lib.elem atria nixosOff.environment.systemPackages;
    "parts asked for while the module is off warn, and the module on does not" =
      lib.any (lib.hasInfix "programs.atria.pad.enable, programs.atria.greeter.enable, programs.atria.pinentry.enable, programs.atria.screencastChooser.enable set without programs.atria.enable") nixosOff.warnings
      && !lib.any (lib.hasInfix "set without programs.atria.enable") nixos.warnings;
    "home-manager parts asked for while the module is off do nothing and warn" =
      !lib.hasInfix "pinentry-atria" (toString homeOff.config.services.gpg-agent.pinentry.package)
      && !(homeOff.config.xdg.dataFile ? "dbus-1/services/org.freedesktop.Notifications.service")
      && lib.any (lib.hasInfix "programs.atria.pinentry.enable, programs.atria.notifications.activation.enable set without programs.atria.enable") homeOff.config.warnings;
    "the module brings the lock's PAM service" = nixos.security.pam.services ? atria-lock;
    "a part that needs another module's service warns while that is off" =
      lib.any (lib.hasInfix "xdg.portal.wlr.enable") nixosChooser.warnings
      && lib.any (lib.hasInfix "programs.gnupg.agent.enable") nixosPinentry.warnings
      && lib.any (lib.hasInfix "services.gpg-agent.enable") homePinentry.config.warnings;
    "a host's own greetd command wins over the greeter's" =
      (nixosWithGreetd { services.greetd.settings.default_session.command = "true"; }).services.greetd.settings.default_session.command == "true";
    "the greeter's command wins over another greeter module's default, without a conflict" =
      lib.hasInfix "atria-greeter" (nixosWithGreetd (if builtins.pathExists "${nixpkgs}/nixos/modules/programs/regreet.nix" then { programs.regreet.enable = true; } else { services.displayManager.regreet.enable = true; })).services.greetd.settings.default_session.command;
  };
  failed = lib.attrNames (lib.filterAttrs (_: holds: !holds) expectations);
in
{
  # greetd runs the greeter in sway in a VM: logging in, refusals, and the remembered choice (docs/testing.md)
  greeter-vm = pkgs.testers.runNixOSTest {
    name = "atria-greeter";
    nodes.machine = { pkgs, ... }: {
      imports = [ self.nixosModules.default ];
      programs.atria = { enable = true; greeter.enable = true; };
      services.displayManager.sessionPackages = [
        (testSession "marker-a" "Marker A")
        (testSession "marker-b" "Marker B")
      ];
      users.users = {
        alice = { isNormalUser = true; password = "alicepass"; };
        bob = { isNormalUser = true; password = "bobpass"; };
      };
      security.polkit.enable = true;
      environment.systemPackages = [ pkgs.jq ];
      # a GitHub runner's VM: modest
      virtualisation.memorySize = 1024;
      hardware.graphics.enable = true;
      fonts.packages = [ pkgs.dejavu_fonts ];
      # sway and the runtime render in software; pam_env hands these to the greeter's session
      environment.sessionVariables = {
        WLR_RENDERER = "pixman";
        RUST_LOG = "info,atria_greetd=debug,atria_session=debug";
      };
      # sway doesn't start on the default display (nixos/tests/sway.nix)
      virtualisation.qemu.options = [ "-vga none -device virtio-gpu-pci" ];
    };
    testScript = ''
      LOG = "journalctl -b -o cat --no-pager"
      # with the structured fields tracing-journald writes
      FIELDS = "journalctl -b -o verbose --no-pager"
      JSON = "journalctl -b -o json --no-pager"

      def wait(command):
          try:
              machine.wait_until_succeeds(command, timeout=60)
          except Exception:
              # what the greeter said, for whoever reads the failure
              print(machine.execute(f"{LOG} | grep -v -e kernel -e systemd -e pam_unix | tail -60")[1])
              print(machine.execute("ps -eo user,pid,args | grep -e atria -e sway")[1])
              raise

      def greeter_shown(times):
          wait(f"[ $({LOG} | grep -c 'first frame') -ge {times} ]")

      def end_session(user, marker):
          machine.succeed(f"rm {marker}")
          machine.succeed(f"loginctl terminate-user {user}")

      start_all()
      machine.wait_for_unit("greetd.service")
      greeter_shown(1)

      with subtest("a wrong password is refused and the greeter stays"):
          machine.send_chars("nopenope\n")
          wait(f"{FIELDS} | grep -i 'AuthError'")
          machine.fail("test -e /home/alice/session-started")
          machine.succeed("pgrep -x atria")
          machine.fail("loginctl list-sessions --no-legend | grep -w alice")
          machine.screenshot("refused")

      with subtest("the right password starts the first user's first session"):
          machine.send_chars("alicepass\n")
          machine.wait_for_file("/home/alice/session-started")
          assert machine.succeed("cat /home/alice/session-started").strip() == "marker-a"
          assert machine.succeed("stat -c %U /home/alice/session-started").strip() == "alice"
          assert "alice" in machine.succeed("cat /var/lib/atria-greeter/atria/greetd.json")
          # the runtime quit and took the greeter's sway with it
          machine.wait_until_fails("pgrep -u greeter -x sway")

      with subtest("the greeter is back after the session, and chooses by keyboard"):
          end_session("alice", "/home/alice/session-started")
          greeter_shown(2)
          machine.send_key("down")
          machine.send_key("pgdn")
          machine.send_chars("bobpass\n")
          machine.wait_for_file("/home/bob/session-started")
          assert machine.succeed("cat /home/bob/session-started").strip() == "marker-b"
          assert machine.succeed("stat -c %U /home/bob/session-started").strip() == "bob"
          state = machine.succeed("cat /var/lib/atria-greeter/atria/greetd.json")
          assert "bob" in state and "marker-b" in state, state

      with subtest("the remembered user and session are preselected"):
          end_session("bob", "/home/bob/session-started")
          greeter_shown(3)
          machine.send_chars("bobpass\n")
          machine.wait_for_file("/home/bob/session-started")
          assert machine.succeed("cat /home/bob/session-started").strip() == "marker-b"

      with subtest("no password reached the log"):
          machine.fail(f"{JSON} | grep -F -e alicepass -e bobpass -e nopenope")

      with subtest("power actions are offered as logind allows them"):
          for method in ["CanPowerOff", "CanReboot", "CanSuspend"]:
              machine.succeed(f"{JSON} | jq -e 'select(.MESSAGE == \"logind answered\" and .F_METHOD == \"{method}\" and .F_ANSWER == \"yes\")'")
    '';
  };

  # the lock with real PAM, logind, sway and the home-manager unit: a wrong password, crash loops, a hung shell, a hung password check and the right password (docs/testing.md, "Walks")
  lock-vm = pkgs.testers.runNixOSTest {
    name = "atria-lock";
    nodes.machine = { pkgs, config, options, ... }: {
      imports = [ self.nixosModules.default home-manager.nixosModules.home-manager ];
      programs.atria.enable = true;
      # a second module in the lock's stack that hangs while /tmp/hang exists; optional and before pam_unix, whose success would end the stack first
      security.pam.services.atria-lock.rules.auth.hang = {
        order = config.security.pam.services.atria-lock.rules.auth.unix.order - 10;
        control = "optional";
        modulePath = "${pkgs.pam}/lib/security/pam_exec.so";
        args = [ "quiet" "${pkgs.writeShellScript "lock-vm-hang" "while [ -e /tmp/hang ]; do sleep 1; done"}" ];
      };
      # real fprintd with libfprint's virtual device: it takes commands (`SCAN <id>`) on a socket that exists while fprintd has the reader open, in the unit's one writable directory
      services.fprintd.enable = true;
      systemd.services.fprintd.environment.FP_VIRTUAL_DEVICE = "/var/lib/fprint/virtual-device.sock";
      # pam_fprintd in a conversation of its own beside the password
      programs.atria.lock.methods.fingerprint = { passive = true; pam.fprintAuth = true; };
      # the lock's stack gets pam_limits in its session section from these, and the user manager's default is the limit the helper runs under
      security.pam.loginLimits = [ { domain = "alice"; type = "-"; item = "memlock"; value = 8192; } ];
      # the release before `settings` takes the text
      systemd.user = if options.systemd.user ? settings then { settings.Manager.DefaultLimitMEMLOCK = "8M"; } else { extraConfig = "DefaultLimitMEMLOCK=8M"; };
      programs.sway.enable = true;
      users.users.alice = { isNormalUser = true; uid = 1000; password = "alicepass"; };
      services.getty.autologinUser = "alice";
      # the unit as users get it, not a shell loop: its restart policy and watchdog are under test
      home-manager.useGlobalPkgs = true;
      home-manager.users.alice = {
        imports = [ self.homeModules.default ];
        home.stateVersion = "25.11";
        programs.atria = { enable = true; configDir = ../examples/features/lock; lock.methods = { password = { }; fingerprint.passive = true; }; };
        wayland.systemd.target = "atria-test.target";
        # `msg elements` reads the lock window's methods line
        systemd.user.services.atria.Service.Environment = [ "ATRIA_TEST_MODE=1" ];
        systemd.user.targets.atria-test.Unit.Description = "the test's graphical session";
      };
      programs.bash.loginShellInit = ''
        if [ "$(tty)" = /dev/tty1 ]; then
          exec sway --config ${pkgs.writeText "lock-vm-sway" "exec systemd-cat -t session sh -c 'until systemctl --user cat atria.service; do sleep 0.2; done; systemctl --user import-environment; systemctl --user start atria-test.target'"}
        fi
      '';
      environment.systemPackages = [ pkgs.grim pkgs.jq pkgs.socat pkgs.mkpasswd ];
      # sway, the shell and its software renderer compete for one core otherwise, and the relock is timed
      virtualisation.cores = 2;
      virtualisation.memorySize = 1024;
      hardware.graphics.enable = true;
      fonts.packages = [ pkgs.dejavu_fonts ];
      environment.sessionVariables = {
        WLR_RENDERER = "pixman";
        RUST_LOG = "info";
      };
      # sway doesn't start on the default display (nixos/tests/sway.nix)
      virtualisation.qemu.options = [ "-vga none -device virtio-gpu-pci" ];
    };
    testScript = ''
      import time

      LOG = "journalctl -b -o cat --no-pager"
      JSON = "journalctl -b -o json --no-pager"
      AS_ALICE = "su alice -c 'XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-1 {}'"
      ALICE = AS_ALICE
      MARKER = "/run/user/1000/atria/wayland-1/locked"
      # libfprint's virtual device listens here while fprintd has the reader open (the file stays behind afterwards, so the claim is the listening socket)
      FP_SOCKET = "/var/lib/fprint/virtual-device.sock"
      FP_CLAIMED = f"ss -xlH | grep -q ' {FP_SOCKET} '"

      def wait(command, timeout=60):
          try:
              machine.wait_until_succeeds(command, timeout=timeout)
          except Exception:
              print(machine.execute(f"{LOG} | grep -v -e kernel -e systemd | tail -60")[1])
              raise

      def unit(properties):
          return machine.succeed(ALICE.format(f"systemctl --user show {properties} atria")).strip()

      def main_pid():
          return machine.succeed(ALICE.format("systemctl --user show -p MainPID --value atria")).strip()

      def lock_windows():
          stats = machine.succeed(ALICE.format("atria msg stats"))
          return len([line for line in stats.splitlines() if "Locker" in line and " shown " in line])

      def reader(command):
          """One command for the virtual reader, queued until a verification or an enrolment takes it."""
          machine.wait_until_succeeds(FP_CLAIMED, timeout=30)
          machine.succeed(f"printf '{command}' | socat -t0.5 - UNIX-CONNECT:{FP_SOCKET}")

      def scan(finger):
          reader(f"SCAN {finger}")

      METHODS = ALICE.format("atria msg elements atria-lock --id methods")

      def reader_released():
          machine.wait_until_fails(FP_CLAIMED, timeout=30)

      def lock_session():
          machine.succeed("loginctl lock-sessions")
          wait(f"test -e {MARKER}")
          wait(f"{ALICE.format('atria msg stats')} | grep -q 'Locker.* shown '")

      def locked_again(times):
          wait(f"[ $({LOG} | grep -c 'session locked again') -ge {times} ]")

      def relocks(times):
          """The (journal time in microseconds, ms since the shell started) of each relock."""
          rows = machine.succeed(f"{JSON} | jq -r 'select(.MESSAGE == \"session locked again\") | \"\\(.__REALTIME_TIMESTAMP) \\(.F_ELAPSED_MS)\"'").split("\n")
          return [tuple(int(field) for field in row.split()) for row in rows if row][:times]

      start_all()
      machine.wait_for_unit("multi-user.target")
      wait(ALICE.format("atria msg stats"))
      machine.fail(f"test -e {MARKER}")

      with subtest("the unit restarts without end and sets no watchdog of its own"):
          assert "StartLimitIntervalUSec=0" in unit("-p StartLimitIntervalUSec")
          assert "RestartUSec=100ms" in unit("-p RestartUSec")
          assert "NotifyAccess=main" in unit("-p NotifyAccess")
          assert "WatchdogUSec=0" in unit("-p WatchdogUSec"), unit("-p WatchdogUSec")

      with subtest("logind's lock request locks the session, and the watchdog is armed meanwhile"):
          machine.succeed("loginctl lock-sessions")
          wait(f"test -e {MARKER}")
          wait(f"{ALICE.format('atria msg stats')} | grep -q 'Locker.* shown '")
          wait(f"{ALICE.format('systemctl --user show -p WatchdogUSec atria')} | grep -qx WatchdogUSec=15s")
          machine.screenshot("locked")

      with subtest("msg quit is refused while locked, and the shell keeps running"):
          pid = main_pid()
          out = machine.fail(ALICE.format("atria msg quit 2>&1"))
          assert "the session is locked" in out, out
          assert "systemctl --user stop atria" in out, out
          machine.sleep(1)
          assert main_pid() == pid
          assert lock_windows() > 0

      with subtest("a wrong password is refused and the session stays locked"):
          machine.send_chars("nopenope\n")
          wait(f"{LOG} | grep -i -e 'password check failed' -e 'authentication failure'")
          machine.sleep(1)
          assert lock_windows() > 0
          machine.succeed(f"test -e {MARKER}")
          machine.screenshot("refused")

      with subtest("a shell that crashes while locked is back, locking, within a second"):
          killed = int(machine.succeed("date +%s%N; pkill -KILL -x atria").split()[0]) // 1000
          locked_again(1)
          (at, elapsed_ms) = relocks(1)[0]
          crash_to_locked_ms = (at - killed) / 1000
          print(f"crash to locked: {crash_to_locked_ms:.0f} ms (the shell's own clock from its start: {elapsed_ms} ms)")
          # about 0.6 s alone; the other checks' builds share the host and stretched it to 5.2 s once, so the gate only catches a gross regression
          assert crash_to_locked_ms < 10000, crash_to_locked_ms

      with subtest("a crash loop while locked never reaches a start limit, and the password still unlocks"):
          wait(f"{ALICE.format('atria msg stats')} | grep -q 'Locker.* shown '")
          began = int(machine.succeed("date +%s"))
          for kill in range(5):
              before = main_pid()
              machine.succeed("pkill -KILL -x atria")
              wait(f"[ \"$({ALICE.format('systemctl --user show -p MainPID --value atria')})\" -gt 0 ] && [ \"$({ALICE.format('systemctl --user show -p MainPID --value atria')})\" != {before} ]", timeout=60)
              # a shell killed before it locked again would leave no milestone, and no lock to take over
              locked_again(2 + kill)
          took = int(machine.succeed("date +%s")) - began
          print(f"five more kills took {took} s")
          assert "failed" not in machine.succeed(ALICE.format("systemctl --user is-active atria || true"))
          assert int(unit("-p NRestarts").split("=")[1]) >= 6, unit("-p NRestarts")
          locked_again(6)
          machine.succeed(f"test -e {MARKER}")
          machine.screenshot("after-crash-loop")

      with subtest("a shell that has run for 30 s has the restart ramp reset"):
          wait(f"{LOG} | grep -i 'resetting restart counter'", timeout=60)
          wait(f"{ALICE.format('systemctl --user show -p NRestarts atria')} | grep -qx NRestarts=0", timeout=60)

      with subtest("a hung shell is killed by the watchdog while locked, and its restart locks again"):
          pid = main_pid()
          machine.succeed(f"kill -STOP {pid}")
          wait(f"[ \"$({ALICE.format('systemctl --user show -p MainPID --value atria')})\" != {pid} ]", timeout=120)
          wait(f"{LOG} | grep -i 'watchdog'")
          locked_again(7)
          machine.succeed(f"test -e {MARKER}")

      with subtest("a password check that hangs is killed, and the shell stays locked and running"):
          HELPER = "bin/atria-lock-auth --method atria-lock$"
          machine.succeed("touch /tmp/hang")
          pid = main_pid()
          machine.send_chars("alicepass\n")
          wait(f"pgrep -f '{HELPER}'")
          machine.succeed(f"pkill -KILL -f '{HELPER}'")
          # a helper killed from outside ends without a verdict and logs nothing: the check is over when the process is gone
          machine.wait_until_fails(f"pgrep -f '{HELPER}'", timeout=60)
          machine.sleep(1)
          assert main_pid() == pid
          assert lock_windows() > 0
          machine.succeed(f"test -e {MARKER}")
          machine.succeed(ALICE.format("atria msg stats"))
          machine.fail("pgrep -f 'bin/atria-lock-auth --method atria-lock$'")
          machine.succeed("rm /tmp/hang")

      with subtest("the right password unlocks, and the watchdog is let go"):
          machine.send_chars("alicepass\n")
          machine.wait_until_succeeds(f"! test -e {MARKER}", timeout=60)
          assert lock_windows() == 0
          wait(f"{ALICE.format('systemctl --user show -p WatchdogUSec atria')} | grep -qx WatchdogUSec=0")
          machine.screenshot("unlocked")

      with subtest("an unlocked shell is not watched: a stopped one is left alone"):
          pid = main_pid()
          machine.succeed(f"kill -STOP {pid}")
          machine.sleep(25)
          assert main_pid() == pid
          machine.succeed(f"kill -CONT {pid}")

      with subtest("a finger is enrolled with real fprintd on libfprint's virtual reader"):
          began = time.time()
          machine.execute("(fprintd-enroll alice > /tmp/enroll.log 2>&1 &)")
          for _ in range(5):
              scan("alice-finger")
          wait("grep -q enroll-completed /tmp/enroll.log")
          reader_released()
          assert "right-index-finger" in machine.succeed("fprintd-list alice")
          print(f"enrolment: {time.time() - began:.1f} s")

      with subtest("pam_fprintd beside the password claims the reader while locked, and a matching scan unlocks"):
          began = time.time()
          machine.fail(FP_CLAIMED)
          lock_session()
          wait(f"{METHODS} | grep -q 'Fingerprint active'")
          machine.wait_until_succeeds(FP_CLAIMED, timeout=30)
          print(machine.succeed(METHODS))
          machine.screenshot("fingerprint-active")
          # an unclear scan is a hint (verify-retry-scan): pam_fprintd says so and the verification goes on
          reader("RETRY 0")
          wait(f"{METHODS} | grep -qE ', (info|error) '")
          print(machine.succeed(METHODS))
          machine.succeed(FP_CLAIMED)
          scan("alice-finger")
          machine.wait_until_succeeds(f"! test -e {MARKER}", timeout=60)
          assert lock_windows() == 0
          reader_released()
          print(f"lock, match, unlock: {time.time() - began:.1f} s")

      with subtest("a refused conversation lets the reader go, and the password still unlocks"):
          began = time.time()
          lock_session()
          wait(f"{METHODS} | grep -q 'Fingerprint active'")
          # pam_fprintd's own limit (three tries) ends the conversation as a refusal
          for _ in range(3):
              scan("stranger")
          wait(f"{METHODS} | grep -qE 'Fingerprint (paused|exhausted)'")
          print(machine.succeed(METHODS))
          reader_released()
          machine.screenshot("fingerprint-refused")
          machine.succeed(f"test -e {MARKER}")
          machine.send_chars("alicepass\n")
          machine.wait_until_succeeds(f"! test -e {MARKER}", timeout=60)
          assert lock_windows() == 0
          print(f"lock, three misses, password: {time.time() - began:.1f} s")

      with subtest("an unplugged reader ends the conversation, and the password unlocks"):
          began = time.time()
          lock_session()
          wait(f"{METHODS} | grep -q 'Fingerprint active'")
          reader("UNPLUG")
          wait(f"{METHODS} | grep -qvE 'Fingerprint active'")
          print(machine.succeed(METHODS))
          machine.screenshot("fingerprint-unplugged")
          machine.send_chars("alicepass\n")
          machine.wait_until_succeeds(f"! test -e {MARKER}", timeout=60)
          assert lock_windows() == 0
          machine.succeed("systemctl restart fprintd")
          print(f"lock, unplug, password: {time.time() - began:.1f} s")

      with subtest("the right password unlocks under an 8 MiB memlock limit and a costly hash"):
          began = time.time()
          pam = machine.succeed("cat /etc/pam.d/atria-lock")
          for section in ["auth", "account", "session"]:
              assert f"\n{section} " in "\n" + pam, pam
          assert "pam_limits.so" in pam, pam
          limits = [word for word in pam.split() if word.startswith("conf=")][0].removeprefix("conf=")
          assert "alice - memlock 8192" in machine.succeed(f"cat {limits}"), limits
          assert unit("-p LimitMEMLOCK") == "LimitMEMLOCK=8388608", unit("-p LimitMEMLOCK")
          # yescrypt's working memory doubles with each cost step: 128 MiB at 8, where the default 5 takes 16 MiB
          hashed = machine.succeed("mkpasswd -m yescrypt -R 8 alicepass").strip()
          assert hashed.startswith("$y$"), hashed
          machine.succeed(f"usermod -p '{hashed}' alice")
          shadow = machine.succeed("grep '^alice:' /etc/shadow")
          assert "alice:$y$" in shadow and "$j9T$" not in shadow, shadow
          lock_session()
          machine.send_chars("alicepass\n")
          machine.wait_until_succeeds(f"! test -e {MARKER}", timeout=120)
          assert lock_windows() == 0
          machine.fail(f"{LOG} | grep -e 'faulty module' -e 'failed to map segment'")
          print(f"lock and unlock with the costly hash: {time.time() - began:.1f} s")

      with subtest("the helper authenticates under every memlock limit near its address space"):
          # mlockall(CURRENT | FUTURE) takes effect only when the process already maps less than the limit, and then
          # fails the next mapping past it (a PAM module's): the window is where the helper's address space lies, so
          # the limits run from it up to 8 MiB, the hard limit
          began = time.time()
          helper = "atria-lock-auth --method atria-lock"
          (status, out) = machine.execute(f"su alice -c '(sleep 3 | {helper}) & sleep 1; grep -H VmSize /proc/$(pgrep -u alice -f \"^{helper}$\")/status; wait' 2>&1")
          size_kib = int([line for line in out.splitlines() if "VmSize" in line][-1].split()[1])
          print(f"the helper maps {size_kib} KiB before it reads its input")
          refused = []
          for limit_kib in list(range(size_kib, 8192, 256)) + [8192]:
              status, out = machine.execute(f"echo alicepass | su alice -c 'prlimit --memlock={limit_kib * 1024} {helper} 2>&1'")
              if status != 0:
                  refused.append((limit_kib, status, out.strip()))
          print(f"limits tried from {size_kib} KiB to 8192 KiB: {len(refused)} refused")
          assert not refused, refused
          print(f"limit sweep: {time.time() - began:.1f} s")

      with subtest("no password reached the log"):
          machine.fail(f"{LOG} | grep -F -e alicepass -e nopenope")
    '';
  };

  # the Polkit agent with real polkitd, polkit's helper, PAM and sway: pkexec's dialog, a wrong password, the right one, and both ways to cancel (docs/testing.md, "Walks")
  polkit-vm = pkgs.testers.runNixOSTest {
    name = "atria-polkit";
    nodes.machine = { pkgs, config, options, ... }: let
      # the polkit feature's windows and the lock feature's lock window, for a request while locked
      shellConfig = pkgs.runCommand "atria-polkit-lock-config" { } ''
        mkdir $out
        cp ${../examples/features/polkit/shell.slint} $out/polkit.slint
        cp ${../examples/features/lock/shell.slint} $out/lock.slint
        printf '%s\n' 'export { Agent, Bar, Dialog } from "polkit.slint";' 'export { Locker } from "lock.slint";' > $out/shell.slint
      '';
    in {
      imports = [ self.nixosModules.default ];
      programs.atria.enable = true;
      programs.sway.enable = true;
      # the test's command: pkexec needs its setuid wrapper; the agent's helper is polkit's socket unit
      security.polkit = { enable = true; } // lib.optionalAttrs (options.security.polkit ? enablePkexecWrapper) { enablePkexecWrapper = true; };
      # stands in for a fingerprint reader or a security key: it runs when polkit-1's stack starts, before any password is asked; optional and before pam_unix, so it changes no verdict
      security.pam.services.polkit-1.rules.auth.started = {
        order = config.security.pam.services.polkit-1.rules.auth.unix.order - 10;
        control = "optional";
        modulePath = "${pkgs.pam}/lib/security/pam_exec.so";
        args = [ "quiet" "${pkgs.writeShellScript "polkit-vm-pam-started" "${pkgs.util-linux}/bin/logger -t polkit-vm polkit-vm-pam-conversation"}" ];
      };
      # wheel: polkit's admin identity on NixOS, so alice authenticates as herself
      users.users.alice = { isNormalUser = true; uid = 1000; password = "alicepass"; extraGroups = [ "wheel" ]; };
      services.getty.autologinUser = "alice";
      programs.bash.loginShellInit = ''
        if [ "$(tty)" = /dev/tty1 ]; then
          exec sway --config ${pkgs.writeText "polkit-vm-sway" "exec systemd-cat -t atria atria --config ${shellConfig}"}
        fi
      '';
      environment.systemPackages = [ pkgs.grim ];
      virtualisation.memorySize = 1024;
      hardware.graphics.enable = true;
      fonts.packages = [ pkgs.dejavu_fonts ];
      environment.sessionVariables = {
        WLR_RENDERER = "pixman";
        RUST_LOG = "info,atria_polkit=debug";
      };
      # sway doesn't start on the default display (nixos/tests/sway.nix)
      virtualisation.qemu.options = [ "-vga none -device virtio-gpu-pci" ];
    };
    testScript = ''
      LOG = "journalctl -b -o cat --no-pager"
      ALICE = "su alice -c 'XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-1 {}'"

      def wait(command):
          try:
              machine.wait_until_succeeds(command, timeout=60)
          except Exception:
              print(machine.execute(f"{LOG} | grep -v -e kernel -e systemd | tail -60")[1])
              print(machine.execute("journalctl -b -o verbose --no-pager | grep -E '^ +(ERROR|RESTART_IN)=' | tail -20")[1])
              print(machine.execute("ls -la /run/wrappers/bin/; cat /tmp/err-*; journalctl -b -u polkit --no-pager | tail -20; loginctl list-sessions; ps aux | grep -e pkexec -e polkit")[1])
              raise

      def dialog_shown():
          stats = machine.succeed(ALICE.format("atria msg stats"))
          return len([line for line in stats.splitlines() if "Dialog" in line and " shown " in line])

      def dialog_gone():
          wait("! " + ALICE.format("atria msg stats") + " | grep -q 'Dialog.* shown '")

      def ask(n, shown=True):
          # pkexec must run in alice's logind session for polkit to find her agent: sway starts it
          machine.succeed(f"printf '%s\\n' '#!/bin/sh' '/run/wrappers/bin/pkexec id -u > /tmp/out-{n} 2> /tmp/err-{n}' 'echo $? > /tmp/rc-{n}' > /tmp/ask-{n}.sh && chmod 755 /tmp/ask-{n}.sh")
          # the running sway's socket: one that aborted at start and was started again by the autologin leaves its socket behind
          machine.succeed(ALICE.format(f"swaymsg -s /run/user/1000/sway-ipc.1000.$(pgrep -x -u alice sway).sock exec /tmp/ask-{n}.sh"))
          wait(f"[ $({LOG} | grep -c 'polkit asks for authentication') -ge {n} ]")
          if shown:
              wait(ALICE.format("atria msg stats") + " | grep -q 'Dialog.* shown '")
          # PAM's question comes once the dialog has drawn; a moment more, and its 500 ms arming
          machine.sleep(2)

      start_all()
      machine.wait_for_unit("multi-user.target")
      wait(ALICE.format("atria msg stats"))
      wait(f"{LOG} | grep -F 'registered as the session'")
      assert dialog_shown() == 0

      with subtest("a wrong password is refused and the dialog asks again"):
          ask(1)
          machine.screenshot("dialog")
          machine.send_chars("nopenope\n")
          wait(f"{LOG} | grep -i -e 'pam_authenticate failed' -e 'authentication failure'")
          wait(f"[ $({LOG} | grep -c \"starting polkit's helper\") -ge 2 ]")
          machine.sleep(2)
          assert dialog_shown() > 0
          machine.fail("test -e /tmp/rc-1")
          machine.screenshot("refused")

      with subtest("the right password runs the command as root and closes the dialog"):
          machine.send_chars("alicepass\n")
          wait("test -e /tmp/rc-1")
          assert machine.succeed("cat /tmp/out-1").strip() == "0"
          assert machine.succeed("cat /tmp/rc-1").strip() == "0"
          dialog_gone()
          machine.screenshot("done")

      with subtest("cancelling in the dialog dismisses pkexec"):
          ask(2)
          machine.send_key("esc")
          wait("test -e /tmp/rc-2")
          assert machine.succeed("cat /tmp/rc-2").strip() != "0"
          machine.fail("test -s /tmp/out-2")
          dialog_gone()

      with subtest("pkexec going away takes the dialog down"):
          ask(3)
          machine.succeed("pkill -x pkexec")
          dialog_gone()

      with subtest("a request while locked waits for the unlock, which doesn't answer it"):
          MARKER = "/run/user/1000/atria/wayland-1/locked"
          machine.succeed("loginctl lock-sessions")
          wait(f"test -e {MARKER}")
          wait(ALICE.format("atria msg stats") + " | grep -q 'Locker.* shown '")
          ask(4, shown=False)
          machine.sleep(2)
          machine.fail("test -e /tmp/rc-4")
          machine.screenshot("locked-request")
          machine.send_chars("alicepass\n")
          wait(f"! test -e {MARKER}")
          # the same password went to the lock only: the request still waits for its own
          machine.sleep(3)
          machine.fail("test -e /tmp/rc-4")
          wait(ALICE.format("atria msg stats") + " | grep -q 'Dialog.* shown '")
          machine.sleep(2)
          machine.screenshot("after-unlock")
          machine.send_chars("alicepass\n")
          wait("test -e /tmp/rc-4")
          assert machine.succeed("cat /tmp/out-4").strip() == "0"
          assert machine.succeed("cat /tmp/rc-4").strip() == "0"
          dialog_gone()

      with subtest("no PAM conversation starts behind the lock, and one does after the unlock"):
          # polkit's helper unit has a private /tmp: its PAM stack marks each conversation in the journal
          def pam_starts():
              return int(machine.succeed(f"{LOG} | grep -c 'polkit-vm-pam-conversation' || true").strip())
          before = pam_starts()
          machine.succeed("loginctl lock-sessions")
          wait(f"test -e {MARKER}")
          wait(ALICE.format("atria msg stats") + " | grep -q 'Locker.* shown '")
          ask(5, shown=False)
          # a touch on a reader in this time would have approved pkexec
          machine.sleep(10)
          assert pam_starts() == before, "a PAM conversation started behind the lock"
          machine.fail("test -e /tmp/rc-5")
          machine.send_chars("alicepass\n")
          wait(f"! test -e {MARKER}")
          wait(ALICE.format("atria msg stats") + " | grep -q 'Dialog.* shown '")
          wait(f"[ $({LOG} | grep -c 'polkit-vm-pam-conversation') -gt {before} ]")
          machine.sleep(2)
          machine.send_chars("alicepass\n")
          wait("test -e /tmp/rc-5")
          assert machine.succeed("cat /tmp/rc-5").strip() == "0"
          dialog_gone()

      with subtest("a password typed for a request polkitd replaced doesn't reach the next one"):
          helpers = int(machine.succeed(f"{LOG} | grep -c \"starting polkit's helper\" || true").strip())
          ask(6)
          wait(f"[ $({LOG} | grep -c \"starting polkit's helper\") -gt {helpers} ]")
          machine.sleep(2)
          # alice's password, but for the first request
          machine.send_chars("alice")
          # the second queues behind the first, which polkitd then cancels: the second takes the dialog
          ask(7, shown=False)
          machine.succeed("pkill -o -x pkexec")
          wait("test -e /tmp/rc-6")
          wait(f"[ $({LOG} | grep -c \"starting polkit's helper\") -gt {helpers + 1} ]")
          machine.sleep(2)
          # the field was cleared when the request changed: this is not alice's password
          machine.send_chars("pass\n")
          wait(f"[ $({LOG} | grep -c \"starting polkit's helper\") -gt {helpers + 2} ]")
          machine.sleep(2)
          machine.fail("test -e /tmp/rc-7")
          machine.send_key("esc")
          wait("test -e /tmp/rc-7")
          assert machine.succeed("cat /tmp/rc-7").strip() != "0"
          machine.fail("test -s /tmp/out-7")
          dialog_gone()

      with subtest("no password reached the log"):
          machine.fail(f"{LOG} | grep -F -e alicepass -e nopenope")
    '';
  };

  # a config that doesn't compile fails the build of the home-manager config; the greeter session
  # (below) builds the same step on a config that does compile
  # evaluated, not built: the store paths of both, without their context, so nothing of that system is built
  modules-eval = pkgs.writeText "atria-modules-eval" (builtins.unsafeDiscardStringContext ''
    ${nixosAllParts.system.build.toplevel.drvPath}
    ${homeAllParts.activationPackage.drvPath}
  '');
  config-check = pkgs.runCommand "atria-config-check"
    { failure = pkgs.testers.testBuildFailure (home { configDir = ../tests/configs/broken; }).config.xdg.configFile.atria.source; }
    ''
      grep -F "error: Unknown property colour in LayerWindow" $failure/testBuildFailure.log
      grep -F -- "--> shell.slint:7:5" $failure/testBuildFailure.log
      grep -F "has problems (atria check" $failure/testBuildFailure.log
      touch $out
    '';

  # builds the greeter session's scripts, which shellcheck, and `atria check` on the greeter's config
  greeter-session = pkgs.runCommand "atria-greeter-session" { } "test -x ${lib.getExe greeterScripts.session} && touch $out";

  # the files home-manager writes, loaded by the runtime in the headless session (docs/testing.md)
  modules = assert lib.assertMsg (failed == [ ]) "the Nix modules: ${lib.concatStringsSep "; " failed}";
    pkgs.runCommand "atria-modules" {
      nativeBuildInputs = [ headless atria ];
      # the sandbox has no /run/opengl-driver: Mesa's software EGL, named directly
      __EGL_VENDOR_LIBRARY_FILENAMES = "${pkgs.mesa}/share/glvnd/egl_vendor.d/50_mesa.json";
      FONTCONFIG_FILE = pkgs.makeFontsConf { fontDirectories = [ pkgs.dejavu_fonts ]; };
    } ''
      generation=${managed.activationPackage}
      unit=$generation/home-files/.config/systemd/user/atria.service
      has_line() {
        grep -qxF "$1" "$unit" || { cat "$unit"; echo "no line '$1' in the unit"; exit 1; }
      }
      # a path that stays the same across generations
      has_line "ExecStart=${lib.getExe atria} --config /home/test/.config/atria"
      has_line "ExecReload=${lib.getExe atria} msg reload"
      has_line "X-Reload-Triggers=${managed.config.xdg.configFile.atria.source}"
      has_line Restart=on-failure
      has_line RestartSec=100ms
      has_line RestartSteps=5
      has_line RestartMaxDelaySec=10s
      has_line StartLimitIntervalSec=0
      has_line NotifyAccess=main
      # the lock's methods reach settings.toml beside the user's settings, with the service left to the runtime's default unless named
      toml=${homeMethods.activationPackage}/home-files/.config/atria/settings.toml
      for line in "[atria.lock.methods.password]" "[atria.lock.methods.fingerprint]" 'label = "Fingerprint"' "passive = true" '[atria.lock.methods.face]' 'pam-service = "howdy-lock"' "[theme]"; do
        grep -qxF "$line" "$toml" || { cat "$toml"; echo "no line '$line' in settings.toml"; exit 1; }
      done
      test -e $generation/home-files/.config/systemd/user/graphical-session.target.wants/atria.service

      export HOME=$TMPDIR XDG_RUNTIME_DIR=$TMPDIR/runtime
      mkdir -m 700 "$XDG_RUNTIME_DIR"
      mkdir -p $HOME/.config
      # as home-manager links it: into the generation's files
      ln -s $generation/home-files/.config/atria $HOME/.config/atria

      log=$TMPDIR/atria.log
      wait_for() {
        local i=0
        until [ "$(grep -c "$1" "$log")" -ge "$2" ]; do
          kill -0 "$pid" 2>/dev/null || { cat "$log"; echo "atria exited"; exit 1; }
          i=$((i + 1))
          [ $i -lt 300 ] || { cat "$log"; echo "no '$1' within 30 s"; exit 1; }
          sleep 0.1
        done
      }

      # a run as the unit starts it: $1 is the unit's own flags, empty or --hot
      run_shell() {
        # emptied here, not by the job's redirect: the job may start after the wait reads the last run's lines
        : >"$log"
        headless run atria --config $HOME/.config/atria $1 >>"$log" 2>&1 &
        pid=$!
        wait_for "first frame" 1
      }
      # as systemd stops the service: a non-zero exit would leave the unit failed
      stop_shell() {
        kill "$pid"
        wait "$pid" || { status=$?; cat "$log"; echo "atria exited $status on SIGTERM"; exit 1; }
        cat "$log" >>"$all"
      }
      # a switch: home-manager replaces the link, here with one to the same files
      switch() {
        ln -sfn ${managed.config.xdg.configFile.atria.source} $HOME/.config/atria
      }
      all=$TMPDIR/all.log
      headless start

      # without --hot (the unit's default with a config directory) a switch and an edit reload nothing
      run_shell ""
      switch
      sleep 2
      [ "$(grep -c reloading "$log")" -eq 0 ] || { cat "$log"; echo "reloaded without --hot"; exit 1; }
      # and ExecReload does
      headless run atria msg reload
      wait_for "reloading" 1
      wait_for "first frame" 2
      stop_shell

      # with --hot a switch reloads by itself
      run_shell --hot
      switch
      wait_for "reloading" 1
      wait_for "first frame" 2
      stop_shell
      headless stop

      if grep -E " (WARN|ERROR) " "$all"; then echo "warnings or errors in the log"; exit 1; fi
      cp "$all" "$out"
    '';
}
