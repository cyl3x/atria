self:
{ config, lib, pkgs, ... }:
let
  cfg = config.programs.atria;
  settings = import ./settings.nix { inherit lib pkgs; };

  # a stable path: a switch replaces the link under the running shell, which reloads (ExecReload) instead of restarting
  dir = "${config.xdg.configHome}/atria";

  # the user's settings with the lock's methods merged in
  allSettings = lib.recursiveUpdate cfg.settings (lib.optionalAttrs (cfg.lock.methods != { }) (settings.lock cfg.lock.methods));
  settingsFile = settings.file allSettings;
  files = lib.optionalAttrs (settingsFile != null) { "settings.toml" = settingsFile; };

  # what `atria check` and the unit read to pick the renderer; software is the default and sets nothing
  rendererEnv = lib.optionals (cfg.renderer == "gpu") [ "ATRIA_RENDERER=gpu" ];

  # one directory behind one link, so the shell never sees a new shell.slint with old settings
  assembled = pkgs.runCommandLocal "atria-config" { } ''
    cp -r --no-preserve=mode ${cfg.configDir} $out
    if [ ! -f $out/shell.slint ]; then
      echo "programs.atria.configDir: ${cfg.configDir} has no shell.slint" >&2
      exit 1
    fi
    ${lib.concatStrings (lib.mapAttrsToList (name: source: ''
      if [ -e $out/${name} ]; then
        echo "programs.atria.configDir: ${cfg.configDir} has its own ${name}, set it there or in the module, not both" >&2
        exit 1
      fi
      cp ${source} $out/${name}
    '') files)}
    # a config that doesn't load would leave the shell with an error window after the switch
    ${lib.concatStringsSep " " rendererEnv} ${lib.getExe cfg.package} check --config $out || {
      echo "programs.atria.configDir: ${cfg.configDir} has problems (atria check, above)" >&2
      exit 1
    }
  '';
  pinentry = import ./pinentry.nix { inherit pkgs; } { atria = cfg.package; inherit (cfg.pinentry) fallback; };

  ignoredParts = lib.filter (part: lib.attrByPath (lib.splitString "." part ++ [ "enable" ]) false cfg) [ "pinentry" "notifications.activation" ];
in
{
  options.programs.atria = {
    enable = lib.mkEnableOption "atria, a desktop shell, as a systemd user service";

    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.callPackage ../nix/relink.nix { unwrapped = self.packages.${pkgs.stdenv.hostPlatform.system}.atria-unwrapped; };
      defaultText = lib.literalExpression "pkgs.callPackage ./relink.nix { unwrapped = atria.packages.\${pkgs.stdenv.hostPlatform.system}.atria-unwrapped; }";
      description = "The atria package. It's also added to {option}`home.packages`, for `atria msg …` in keybindings.";
    };

    configDir = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      example = lib.literalExpression "./shell";
      description = ''
        The config: a directory with `shell.slint` and the `.slint` files it imports. Together with
        `settings` it becomes {file}`$XDG_CONFIG_HOME/atria`, and a switch reloads the running
        shell when that config changed.

        With `null`, {file}`$XDG_CONFIG_HOME/atria` is yours, for example a working copy that
        reloads as you edit it (see `hotReload`); `settings.toml` is linked into it.
      '';
    };

    hotReload = lib.mkOption {
      type = lib.types.bool;
      default = cfg.configDir == null;
      defaultText = lib.literalExpression "config.programs.atria.configDir == null";
      description = ''
        Runs the shell with `--hot`: it watches the config directory and `settings.toml` and reloads
        when they change on disk, for a config you edit in place. Without it, a reload comes from
        `atria msg reload`, which a switch runs when the config it assembled changed.
      '';
    };

    inputMethod = lib.mkOption {
      type = lib.types.enum [ "off" "touch" "always" ];
      default = "off";
      example = "touch";
      description = ''
        Lets the config's `InputMethod` global read and write the text fields of other applications and send them
        keys, for an on-screen keyboard: sets `ATRIA_INPUT_METHOD` in the shell's unit. `touch` binds while the seat
        has a touch device, `always` whenever a window of the config wants it. With `off` the variable is not set and
        `InputMethod.availability` is `not-configured`.

        Binding takes the seat's one input-method slot, so an input method that starts later (fcitx5) is refused
        while it is bound.
      '';
    };

    renderer = lib.mkOption {
      type = lib.types.enum [ "software" "gpu" ];
      default = "software";
      example = "gpu";
      description = ''
        How the shell's windows draw. `software` is the default: it redraws only the damaged rectangle and loads no GL driver, which
        costs less memory and CPU for a shell at rest (`docs/decisions/0044-software-renderer-by-default.md`). `gpu` sets
        `ATRIA_RENDERER=gpu` in the shell's unit and in the config check, for a config that uses `transform-rotation` or
        `transform-scale`, which the software renderer doesn't draw, or a full-screen animation at a high resolution.
      '';
    };

    pinentry = {
      enable = lib.mkEnableOption ''
        the shell as gpg-agent's pinentry: sets `services.gpg-agent.pinentry.package` to `pinentry-atria`, which asks the
        running shell's `Pinentry` global (`examples/features/pinentry/pinentry.slint`). Needs `programs.atria.enable`: the shell it asks is the service above.
        SSH passphrases asked through gpg-agent's SSH support use the same pinentry
      '';

      fallback = lib.mkOption {
        type = lib.types.nullOr lib.types.package;
        default = null;
        example = lib.literalExpression "pkgs.pinentry-curses";
        description = ''
          A pinentry to run when no shell is running or none of its windows shows requests. With `null`, such a request is
          cancelled, which gpg reports as an aborted operation.
        '';
      };
    };

    notifications.activation.enable = lib.mkEnableOption ''
      D-Bus activation of `org.freedesktop.Notifications`: a notification sent before the shell owns the name, at
      login or while the shell restarts, makes the bus start `atria.service`, and the shell takes the notification
      once it has the name. Without it such a notification is lost, or it starts another installed daemon (mako, dunst,
      swaync) that keeps the name for the session.

      Enable it only when the config imports `Notifications`: that service, which takes the name, runs only then. With
      any other config the unit is already running and never takes the name, so the bus keeps each notification waiting
      until its activation timeout (25 s) and then drops it
    '';

    lock.methods = lib.mkOption {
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
            description = "Whether the method runs without typed text (a fingerprint reader, a security key), beside the password. Exactly one method is not passive.";
          };

          pamService = lib.mkOption {
            type = lib.types.nullOr lib.types.str;
            default = null;
            example = "howdy-lock";
            description = "The PAM service the method asks. With `null`, `atria-lock` for `password` and `atria-lock-<name>` for the others, which the NixOS module generates.";
          };
        };
      });
      default = { };
      example = lib.literalExpression ''
        {
          password = { };
          fingerprint = { passive = true; };
        }
      '';
      description = ''
        Written as the `[atria.lock.methods.<name>]` tables of `settings.toml`: the lock's authentication methods. With none, the lock has
        the `password` method only. The PAM services are the system's: the NixOS module's `programs.atria.lock.methods` generates
        them, or {file}`contrib/pam` shows what to install on another system. A config shows the methods through `Lock.methods`.
      '';
    };

    settings = lib.mkOption {
      inherit (settings) type;
      default = { };
      example = lib.literalExpression ''
        {
          theme.accent = "#61afef";
          terminal = "foot";
          icons = { firefox = "web-browser"; };
        }
      '';
      description = ''
        Written as `settings.toml`, an override for values the config has defaults for. Every key
        fills the property of the `Settings` global the config exports, by name; a table fills a
        struct-typed property field by field, or, when `Settings` has no property of its name, the
        exported global of that name in PascalCase, such as `theme` for the example shell's `Theme`.
      '';
    };
  };

  config = lib.mkMerge [
    # a part's enable is ignored while the module is off, which a forgotten `enable` would hide
    {
      warnings = lib.optional (!cfg.enable && ignoredParts != [ ])
        "${lib.concatMapStringsSep ", " (part: "programs.atria.${part}.enable") ignoredParts} set without programs.atria.enable: they do nothing";
    }

    (lib.mkIf (cfg.enable && cfg.pinentry.enable) {
      warnings = lib.optional (!config.services.gpg-agent.enable)
        "programs.atria.pinentry.enable does nothing without services.gpg-agent.enable";
      services.gpg-agent.pinentry.package = lib.mkDefault pinentry;
      # gpg-agent reads its pinentry at start or reload only: a switch that changes it reloads the running agent
      systemd.user.services.gpg-agent.Unit.X-Reload-Triggers = lib.mkIf config.services.gpg-agent.enable [ "${pinentry}" ];
    })

    (lib.mkIf (cfg.enable && cfg.notifications.activation.enable) {
      # the file's Exec is never run: SystemdService wins, and dbus-daemon only wants the key
      xdg.dataFile."dbus-1/services/org.freedesktop.Notifications.service".source = ../contrib/dbus/org.freedesktop.Notifications.service;
    })

    (lib.mkIf cfg.enable {
      home.packages = [ cfg.package ];

      # a path that stays put across generations, for an editor's `slint.libraryPaths`
      xdg.dataFile."atria/ui".source = "${cfg.package}/share/atria/ui";

      xdg.configFile =
        if cfg.configDir == null then
          lib.mapAttrs' (name: source: lib.nameValuePair "atria/${name}" { inherit source; }) files
        else
          { atria.source = assembled; };

      systemd.user.services.atria = {
        Unit = {
          Description = "atria desktop shell";
          PartOf = [ config.wayland.systemd.target ];
          After = [ config.wayland.systemd.target ];
          # an X11 session can reach the same target
          ConditionEnvironment = "WAYLAND_DISPLAY";
          # a failed unit leaves a locked screen red for good, so a crash loop is never given up on
          StartLimitIntervalSec = 0;
          # a switch reloads only when what the shell reads changed; the link is replaced on every switch
          X-Reload-Triggers = if cfg.configDir != null then [ assembled ] else lib.optional (settingsFile != null) settingsFile;
        };
        Service = {
          ExecStart = "${lib.getExe cfg.package} --config ${dir}${lib.optionalString cfg.hotReload " --hot"}";
          ExecReload = "${lib.getExe cfg.package} msg reload";
          Restart = "on-failure";
          # the first restart is quick, so a locked screen is back at once; a crash loop backs off to 10 s, and the shell resets the ramp (RESTART_RESET) after 30 s of running
          RestartSec = "100ms";
          RestartSteps = 5;
          RestartMaxDelaySec = "10s";
          # the shell arms systemd's watchdog at runtime, only while the session is locked; the unit sets no WatchdogSec, which would wake an unlocked shell
          NotifyAccess = "main";
        } // lib.optionalAttrs (cfg.inputMethod != "off" || rendererEnv != [ ]) {
          Environment = lib.optional (cfg.inputMethod != "off") "ATRIA_INPUT_METHOD=${cfg.inputMethod}" ++ rendererEnv;
        };
        Install.WantedBy = [ config.wayland.systemd.target ];
      };
    })
  ];
}
