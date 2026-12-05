## programs\.atria\.enable



Whether to enable atria, a desktop shell, as a systemd user service\.



*Type:*
boolean



*Default:*

```nix
false
```



*Example:*

```nix
true
```

*Declared by:*
 - [nix/home-manager\.nix](../../../nix/home-manager.nix)



## programs\.atria\.package



The atria package\. It’s also added to ` home.packages `, for ` atria msg … ` in keybindings\.



*Type:*
package



*Default:*

```nix
pkgs.callPackage ./relink.nix { unwrapped = atria.packages.${pkgs.stdenv.hostPlatform.system}.atria-unwrapped; }
```

*Declared by:*
 - [nix/home-manager\.nix](../../../nix/home-manager.nix)



## programs\.atria\.configDir

The config: a directory with ` shell.slint ` and the ` .slint ` files it imports\. Together with
` settings ` it becomes ` $XDG_CONFIG_HOME/atria `, and a switch reloads the running
shell when that config changed\.

With ` null `, ` $XDG_CONFIG_HOME/atria ` is yours, for example a working copy that
reloads as you edit it (see ` hotReload `); ` settings.toml ` is linked into it\.



*Type:*
null or absolute path



*Default:*

```nix
null
```



*Example:*

```nix
./shell
```

*Declared by:*
 - [nix/home-manager\.nix](../../../nix/home-manager.nix)



## programs\.atria\.hotReload



Runs the shell with ` --hot `: it watches the config directory and ` settings.toml ` and reloads
when they change on disk, for a config you edit in place\. Without it, a reload comes from
` atria msg reload `, which a switch runs when the config it assembled changed\.



*Type:*
boolean



*Default:*

```nix
config.programs.atria.configDir == null
```

*Declared by:*
 - [nix/home-manager\.nix](../../../nix/home-manager.nix)



## programs\.atria\.inputMethod



Lets the config’s ` InputMethod ` global read and write the text fields of other applications and send them
keys, for an on-screen keyboard: sets ` ATRIA_INPUT_METHOD ` in the shell’s unit\. ` touch ` binds while the seat
has a touch device, ` always ` whenever a window of the config wants it\. With ` off ` the variable is not set and
` InputMethod.availability ` is ` not-configured `\.

Binding takes the seat’s one input-method slot, so an input method that starts later (fcitx5) is refused
while it is bound\.



*Type:*
one of “off”, “touch”, “always”



*Default:*

```nix
"off"
```



*Example:*

```nix
"touch"
```

*Declared by:*
 - [nix/home-manager\.nix](../../../nix/home-manager.nix)



## programs\.atria\.lock\.methods



Written as the ` [atria.lock.methods.<name>] ` tables of ` settings.toml `: the lock’s authentication methods\. With none, the lock has
the ` password ` method only\. The PAM services are the system’s: the NixOS module’s ` programs.atria.lock.methods ` generates
them, or ` contrib/pam ` shows what to install on another system\. A config shows the methods through ` Lock.methods `\.



*Type:*
attribute set of (submodule)



*Default:*

```nix
{ }
```



*Example:*

```nix
{
  password = { };
  fingerprint = { passive = true; };
}

```

*Declared by:*
 - [nix/home-manager\.nix](../../../nix/home-manager.nix)



## programs\.atria\.lock\.methods\.\<name>\.label



What the user sees\. With ` null `, the method’s name with a capital\.



*Type:*
null or string



*Default:*

```nix
null
```



*Example:*

```nix
"Fingerprint"
```

*Declared by:*
 - [nix/home-manager\.nix](../../../nix/home-manager.nix)



## programs\.atria\.lock\.methods\.\<name>\.pamService



The PAM service the method asks\. With ` null `, ` atria-lock ` for ` password ` and ` atria-lock-<name> ` for the others, which the NixOS module generates\.



*Type:*
null or string



*Default:*

```nix
null
```



*Example:*

```nix
"howdy-lock"
```

*Declared by:*
 - [nix/home-manager\.nix](../../../nix/home-manager.nix)



## programs\.atria\.lock\.methods\.\<name>\.passive



Whether the method runs without typed text (a fingerprint reader, a security key), beside the password\. Exactly one method is not passive\.



*Type:*
boolean



*Default:*

```nix
false
```

*Declared by:*
 - [nix/home-manager\.nix](../../../nix/home-manager.nix)



## programs\.atria\.notifications\.activation\.enable



Whether to enable D-Bus activation of ` org.freedesktop.Notifications `: a notification sent before the shell owns the name, at
login or while the shell restarts, makes the bus start ` atria.service `, and the shell takes the notification
once it has the name\. Without it such a notification is lost, or it starts another installed daemon (mako, dunst,
swaync) that keeps the name for the session\.

Enable it only when the config imports ` Notifications `: that service, which takes the name, runs only then\. With
any other config the unit is already running and never takes the name, so the bus keeps each notification waiting
until its activation timeout (25 s) and then drops it
\.



*Type:*
boolean



*Default:*

```nix
false
```



*Example:*

```nix
true
```

*Declared by:*
 - [nix/home-manager\.nix](../../../nix/home-manager.nix)



## programs\.atria\.pinentry\.enable



Whether to enable the shell as gpg-agent’s pinentry: sets ` services.gpg-agent.pinentry.package ` to ` pinentry-atria `, which asks the
running shell’s ` Pinentry ` global (` examples/features/pinentry/pinentry.slint `)\. Needs ` programs.atria.enable `: the shell it asks is the service above\.
SSH passphrases asked through gpg-agent’s SSH support use the same pinentry
\.



*Type:*
boolean



*Default:*

```nix
false
```



*Example:*

```nix
true
```

*Declared by:*
 - [nix/home-manager\.nix](../../../nix/home-manager.nix)



## programs\.atria\.pinentry\.fallback



A pinentry to run when no shell is running or none of its windows shows requests\. With ` null `, such a request is
cancelled, which gpg reports as an aborted operation\.



*Type:*
null or package



*Default:*

```nix
null
```



*Example:*

```nix
pkgs.pinentry-curses
```

*Declared by:*
 - [nix/home-manager\.nix](../../../nix/home-manager.nix)



## programs\.atria\.renderer



How the shell’s windows draw\. ` software ` is the default: it redraws only the damaged rectangle and loads no GL driver, which
costs less memory and CPU for a shell at rest (` docs/decisions/0044-software-renderer-by-default.md `)\. ` gpu ` sets
` ATRIA_RENDERER=gpu ` in the shell’s unit and in the config check, for a config that uses ` transform-rotation ` or
` transform-scale `, which the software renderer doesn’t draw, or a full-screen animation at a high resolution\.



*Type:*
one of “software”, “gpu”



*Default:*

```nix
"software"
```



*Example:*

```nix
"gpu"
```

*Declared by:*
 - [nix/home-manager\.nix](../../../nix/home-manager.nix)



## programs\.atria\.settings



Written as ` settings.toml `, an override for values the config has defaults for\. Every key
fills the property of the ` Settings ` global the config exports, by name; a table fills a
struct-typed property field by field, or, when ` Settings ` has no property of its name, the
exported global of that name in PascalCase, such as ` theme ` for the example shell’s ` Theme `\.



*Type:*
TOML value



*Default:*

```nix
{ }
```



*Example:*

```nix
{
  theme.accent = "#61afef";
  terminal = "foot";
  icons = { firefox = "web-browser"; };
}

```

*Declared by:*
 - [nix/home-manager\.nix](../../../nix/home-manager.nix)


