self:
{ config, lib, pkgs, ... }:
let
  cfg = config.programs.atria;
  greeter = cfg.greeter;
  settings = import ./settings.nix { inherit lib pkgs; };
  settingsFile = settings.file greeter.settings;

  # the service a method asks, as the runtime names it when settings.toml gives none (atria-lock's methods.rs)
  serviceOf = id: if id == "password" then "atria-lock" else "atria-lock-${id}";
  methods = cfg.lock.methods;
  # the factors NixOS adds to every service when they are on system-wide: a method has exactly what its `pam` asks for, so a touch or a
  # token never unlocks a screen by the way of another method's stack
  noFactors = {
    fprintAuth = lib.mkDefault false;
    u2f.enable = lib.mkDefault false;
    yubicoAuth = lib.mkDefault false;
    p11Auth = lib.mkDefault false;
    oathAuth = lib.mkDefault false;
    mysqlAuth = lib.mkDefault false;
    howdy.enable = lib.mkDefault false;
    duoSecurity.enable = lib.mkDefault false;
    googleOsLoginAuthentication = lib.mkDefault false;
    rssh = lib.mkDefault false;
    sshAgentAuth = lib.mkDefault false;
    usshAuth = lib.mkDefault false;
  };
  # no pam_unix: a passive conversation answers every question with an error. No pam_faillock: a conversation nobody is at would count
  # toward locking the password out
  passiveStack = { unixAuth = lib.mkForce false; logFailures = lib.mkForce false; };
  authRules = id: lib.sort (a: b: a.order < b.order) (lib.filter (rule: rule.enable) (lib.attrValues config.security.pam.services.${serviceOf id}.rules.auth));
  endsInDeny = id: let rules = authRules id; in rules != [ ] && lib.hasSuffix "/pam_deny.so" (lib.last rules).modulePath && (lib.last rules).control == "required";

  # the greeter's config with the module's settings.toml next to it, checked: a greeter that
  # doesn't load would fall back to the text greeter at every boot
  greeterConfig = pkgs.runCommandLocal "atria-greeter-config" { } ''
    # -L: a config dir may link files from outside itself, which a copy elsewhere would break
    cp -rL --no-preserve=mode ${greeter.configDir} $out
    ${lib.optionalString (settingsFile != null) ''
      if [ -e $out/settings.toml ]; then
        echo "programs.atria.greeter.configDir: ${greeter.configDir} has its own settings.toml, set it there or in greeter.settings, not both" >&2
        exit 1
      fi
      cp ${settingsFile} $out/settings.toml
    ''}
    ${rendererEnv}${lib.getExe cfg.package} check --config $out || {
      echo "programs.atria.greeter.configDir: ${greeter.configDir} has problems (atria check, above)" >&2
      exit 1
    }
  '';

  # software, the default, sets nothing
  rendererEnv = lib.optionalString (greeter.renderer == "gpu") "ATRIA_RENDERER=gpu ";

  user = config.services.greetd.settings.default_session.user;
  stateDir = "/var/lib/atria-greeter";

  # the compositor's only command: when the runtime exits, which it does once greetd accepted a
  # session, the compositor ends and greetd starts the session; a runtime that fails leaves no
  # mark for the session script, which then runs greetd's text greeter instead
  inCompositor = pkgs.writeShellApplication {
    name = "atria-greeter-in-compositor";
    runtimeInputs = [ pkgs.coreutils pkgs.sway pkgs.systemd ];
    text = ''
      # greetd gives the greeter no log of its own: stderr goes to the journal
      ${rendererEnv}systemd-cat -t atria-greeter ${lib.getExe cfg.package} --config ${greeterConfig} && touch "$ATRIA_GREETER_RESULT/handed-over"
      swaymsg exit
    '';
  };

  keyboard = config.services.xserver.xkb;
  swayConfig = pkgs.writeText "atria-greeter-sway.conf" ''
    input type:keyboard {
      xkb_layout ${keyboard.layout}
      ${lib.optionalString (keyboard.variant != "") "xkb_variant ${keyboard.variant}"}
      ${lib.optionalString (keyboard.options != "") "xkb_options ${keyboard.options}"}
    }
    ${greeter.swayConfig}
    exec ${lib.getExe inCompositor}
  '';

  session = pkgs.writeShellApplication {
    name = "atria-greeter";
    runtimeInputs = [ pkgs.coreutils pkgs.sway ];
    text = ''
      export XDG_STATE_HOME=${stateDir}
      # the greeter user has no home, so the font and shader caches would never persist or be written
      export XDG_CACHE_HOME=${stateDir}/cache
      export XDG_DATA_DIRS=${config.services.displayManager.sessionData.desktops}/share:''${XDG_DATA_DIRS:-/run/current-system/sw/share}
      # sway's exit status says nothing about the runtime, so its command leaves a mark in this directory
      ATRIA_GREETER_RESULT=$(mktemp -d)
      export ATRIA_GREETER_RESULT
      sway --config ${swayConfig} || true
      handed_over=false
      if [ -e "$ATRIA_GREETER_RESULT/handed-over" ]; then handed_over=true; fi
      rm -r "$ATRIA_GREETER_RESULT"
      # greetd starts the session now; without one it would end and restart this greeter, five quick failures stop it for good
      if $handed_over; then exit 0; fi
      echo "atria's greeter failed, greetd's text greeter takes over" >&2
      # no command of the default session is exposed, and a shell is what is left to repair the greeter from
      # shellcheck disable=SC2016
      exec ${lib.getExe' config.services.greetd.package "agreety"} --cmd 'exec "$SHELL" -l'
    '';
  };

  pinentry = import ./pinentry.nix { inherit pkgs; } { atria = cfg.package; inherit (cfg.pinentry) fallback; };

  ignoredParts = lib.filter (part: cfg.${part}.enable) [ "pad" "greeter" "pinentry" "screencastChooser" ];

  padRules = pkgs.writeTextFile {
    name = "atria-pad-udev-rules";
    destination = "/lib/udev/rules.d/70-atria-pad.rules";
    # the file a manual install copies, so the two can't drift
    text = builtins.readFile ../contrib/udev/70-atria-pad.rules;
  };
in
{
  options.programs.atria = {
    enable = lib.mkEnableOption "atria for every user of the system, with the PAM services of the lock's methods (`atria-lock` for the password) that a config's `Lock` global checks";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.callPackage ../nix/relink.nix { unwrapped = self.packages.${pkgs.stdenv.hostPlatform.system}.atria-unwrapped; };
      defaultText = lib.literalExpression "pkgs.callPackage ./relink.nix { unwrapped = atria.packages.\${pkgs.stdenv.hostPlatform.system}.atria-unwrapped; }";
      description = "The atria package.";
    };

    lock = {
      methods = lib.mkOption {
        type = lib.types.attrsOf (lib.types.submodule {
          options = {
            label = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = null;
              example = "Fingerprint";
              description = "What the user sees. With `null`, the method's name with a capital.";
            };

            passive = lib.mkOption {
              type = lib.types.bool;
              default = false;
              description = ''
                Whether the method runs without typed text (a fingerprint reader, a camera, a security key): its conversation starts
                while the session is locked, beside the password, and its success unlocks. A passive stack has no `pam_unix`, no
                `pam_faillock` and answers every question with an error. Exactly one method is not passive: `password`.
              '';
            };

            pam = lib.mkOption {
              # a module of the service, so that mkForce and the like work inside it
              type = lib.types.deferredModule;
              default = { };
              example = lib.literalExpression "{ fprintAuth = true; }";
              description = ''
                Options of the method's PAM service, `security.pam.services.atria-lock` for `password` and `security.pam.services.atria-lock-<name>` for
                every other method. The service has none of the factors NixOS enables system-wide (`services.fprintd.enable`,
                `security.pam.u2f.enable`, ...) unless this turns them on, and ends in `pam_deny`.
              '';
            };
          };
        });
        default = { };
        example = lib.literalExpression ''
          {
            fingerprint = { passive = true; pam.fprintAuth = true; };
            key = { label = "Security key"; passive = true; pam.u2f = { enable = true; settings.cue = true; }; };
          }
        '';
        description = ''
          The lock's authentication methods, each with a PAM service the module generates. `password`, the typed method, is always there;
          a config shows the others through `Lock.methods`. The names and flags reach `settings.toml` through `lock.settings`
          (`[atria.lock.methods.<name>]`); the module does not write the file, which belongs to the user's config.
        '';
      };

      settings = lib.mkOption {
        readOnly = true;
        type = lib.types.attrsOf lib.types.anything;
        default = settings.lock methods;
        defaultText = lib.literalMD "the `atria.lock` table of `settings.toml` that names `lock.methods`";
        example = lib.literalExpression "{ atria.lock.methods.password = { }; }";
        description = ''
          The methods as the `atria.lock` table of the user's `settings.toml`: set it as `programs.atria.settings` of home-manager
          (`osConfig.programs.atria.lock.settings`), or copy it into the config's own file.
        '';
      };
    };

    pad.enable = lib.mkEnableOption "game controllers for the seat's active user" // {
      description = ''
        Whether to give the seat's active user read access to game controllers, for the controller wheel.

        Desktop mode of the wheel (the sticks move the pointer, the D-pad types arrow keys) needs nothing more: it uses
        Wayland's virtual pointer and keyboard, which reach this compositor's seat only, and a compositor without them
        leaves desktop mode off.
      '';
    };

    screencastChooser.enable = lib.mkEnableOption ''
      the shell as xdg-desktop-portal-wlr's screen-share chooser: its `chooser_cmd` runs `atria msg call screencast-chooser`,
      which the config's `screencast-chooser` handler answers (`examples/features/chooser/chooser.slint`). Needs `xdg.portal.wlr.enable`, and
      declines the share while no shell runs
    '';

    pinentry = {
      enable = lib.mkEnableOption ''
        the shell as gpg-agent's pinentry: sets `programs.gnupg.agent.pinentryPackage` to `pinentry-atria`, which asks the
        running shell's `Pinentry` global (`examples/features/pinentry/pinentry.slint`). SSH passphrases asked through gpg-agent's SSH
        support (`programs.gnupg.agent.enableSSHSupport`) use the same pinentry; `ssh-agent`'s own and `SSH_ASKPASS` don't
      '';

      fallback = lib.mkOption {
        type = lib.types.nullOr lib.types.package;
        default = null;
        example = lib.literalExpression "pkgs.pinentry-curses";
        description = ''
          A pinentry to run when no shell is running or none of its windows shows requests (a console login, a crashed
          shell). With `null`, such a request is cancelled, which gpg reports as an aborted operation.
        '';
      };
    };

    greeter = {
      enable = lib.mkEnableOption "an atria greeter config as greetd's session, in sway";

      configDir = lib.mkOption {
        type = lib.types.path;
        default = "${cfg.package}/share/atria/examples/greeter";
        defaultText = lib.literalExpression ''"''${config.programs.atria.package}/share/atria/examples/greeter"'';
        description = "The greeter config directory, with a `shell.slint` that uses the `Greetd` global.";
      };

      settings = lib.mkOption {
        inherit (settings) type;
        default = { };
        example = lib.literalExpression ''
          { theme.background = "#1d2021"; }
        '';
        description = ''
          Written as the greeter config's `settings.toml`: every key fills the property of the
          config's `Settings` global, and a table a struct-typed
          property of `Settings` of its name, or else the exported global of its name. The greeter runs as its own
          user, so it doesn't see a user's settings.
        '';
      };

      renderer = lib.mkOption {
        type = lib.types.enum [ "software" "gpu" ];
        default = "software";
        example = "gpu";
        description = ''
          How the greeter's windows draw. `software` is the default: it redraws only the damaged rectangle and loads no GL driver
          (`docs/decisions/0044-software-renderer-by-default.md`). `gpu` sets `ATRIA_RENDERER=gpu` on the greeter's runtime command
          and on its config check.
        '';
      };

      swayConfig = lib.mkOption {
        type = lib.types.lines;
        default = "";
        example = ''
          output * scale 2
          input type:keyboard xkb_numlock enabled
        '';
        description = ''
          Lines appended to the greeter's sway config, after the keyboard layout from
          `services.xserver.xkb` and before the command that starts the runtime: output scaling,
          another layout, numlock, touchpad tap.
        '';
      };

      # the checks read these files' texts at evaluation; reading the built files would build the package first
      scripts = lib.mkOption {
        internal = true;
        readOnly = true;
        type = lib.types.raw;
        default = { inherit session swayConfig inCompositor; };
        description = "The greeter's session script, its sway config and the script the compositor runs, as derivations.";
      };
    };
  };

  config = lib.mkMerge [
    # a part's enable is ignored while the module is off, which a forgotten `enable` would hide
    {
      warnings = lib.optional (!cfg.enable && ignoredParts != [ ])
        "${lib.concatMapStringsSep ", " (part: "programs.atria.${part}.enable") ignoredParts} set without programs.atria.enable: they do nothing";
    }
    (lib.mkIf cfg.enable (lib.mkMerge [
      {
        environment.systemPackages = [ cfg.package ];

        # the password method is the one every lock has
        programs.atria.lock.methods.password = { };

        # without a service the lock stays unavailable for its typed method and never locks; the other methods' are only unavailable
        # a function module: a plain set in a submodule defines options' values only, so it couldn't import the method's module
        security.pam.services = lib.mapAttrs' (id: method: lib.nameValuePair (serviceOf id)
          ({ ... }: { imports = [ noFactors ] ++ lib.optional method.passive passiveStack ++ [ method.pam ]; })) methods;

        assertions = [
          {
            assertion = lib.length (lib.attrNames methods) <= 8;
            message = "programs.atria.lock.methods: at most 8 methods";
          }
          {
            assertion = lib.all (id: lib.match "[a-z0-9-]{1,64}" id != null) (lib.attrNames methods);
            message = "programs.atria.lock.methods: a name is lowercase letters, digits and `-`, at most 64";
          }
          {
            assertion = lib.attrNames (lib.filterAttrs (_: method: !method.passive) methods) == [ "password" ];
            message = "programs.atria.lock.methods: `password` is the one method that is not passive, and it is never passive itself";
          }
        ] ++ lib.concatMap (id: [
          {
            assertion = endsInDeny id;
            message = "the PAM service ${serviceOf id} of the lock's method `${id}` must end its auth stack in pam_deny";
          }
        ] ++ lib.optional methods.${id}.passive {
          assertion = !lib.any (rule: lib.hasSuffix "/pam_faillock.so" rule.modulePath) (authRules id);
          message = "the PAM service ${serviceOf id} of the passive method `${id}` must not contain pam_faillock: a conversation nobody is at would count toward locking the password out";
        }) (lib.attrNames methods);
      }

      # the rules must sort before 73-seat-late.rules, which applies uaccess: not services.udev.extraRules
      (lib.mkIf cfg.pad.enable {
        services.udev.packages = [ padRules ];
      })

      # xdpw reads one line from stdout: `Monitor: <output>` or `Window: <id>`; nothing declines
      (lib.mkIf cfg.screencastChooser.enable {
        warnings = lib.optional (!config.xdg.portal.wlr.enable)
          "programs.atria.screencastChooser.enable does nothing without xdg.portal.wlr.enable";
        xdg.portal.wlr.settings.screencast = {
          chooser_type = "simple";
          chooser_cmd = "${lib.getExe cfg.package} msg call screencast-chooser";
        };
      })

      # gpg-agent runs the package's main program; mkDefault, so a desktop's own choice is a conflict to see, not a silent win
      (lib.mkIf cfg.pinentry.enable {
        warnings = lib.optional (!config.programs.gnupg.agent.enable)
          "programs.atria.pinentry.enable does nothing without programs.gnupg.agent.enable";
        programs.gnupg.agent.pinentryPackage = lib.mkDefault pinentry;
        # gpg-agent reads its pinentry at start or reload only: a switch that changes it reloads the running agent
        systemd.user.services.gpg-agent.reloadTriggers = lib.mkIf config.programs.gnupg.agent.enable [ pinentry ];
      })

      (lib.mkIf greeter.enable {
        # above other greeter modules' mkDefault (regreet's), which would otherwise conflict, and below a host's own choice
        services.greetd = {
          enable = lib.mkDefault true;
          settings.default_session.command = lib.mkOverride 900 (lib.getExe session);
        };
        # the greeter user has no home: its remembered choice lives here
        systemd.tmpfiles.rules = [ "d ${stateDir} 0755 ${user} ${user} -" ];
      })
    ]))
  ];
}
