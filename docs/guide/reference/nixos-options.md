## programs\.atria\.enable

Whether to enable atria for every user of the system, with the PAM services of the lock’s methods (` atria-lock ` for the password) that a config’s ` Lock ` global checks\.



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
 - [nix/nixos\.nix](../../../nix/nixos.nix)



## programs\.atria\.package



The atria package\.



*Type:*
package



*Default:*

```nix
pkgs.callPackage ./relink.nix { unwrapped = atria.packages.${pkgs.stdenv.hostPlatform.system}.atria-unwrapped; }
```

*Declared by:*
 - [nix/nixos\.nix](../../../nix/nixos.nix)



## programs\.atria\.greeter\.enable



Whether to enable an atria greeter config as greetd’s session, in sway\.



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
 - [nix/nixos\.nix](../../../nix/nixos.nix)



## programs\.atria\.greeter\.configDir



The greeter config directory, with a ` shell.slint ` that uses the ` Greetd ` global\.



*Type:*
absolute path



*Default:*

```nix
"${config.programs.atria.package}/share/atria/examples/greeter"
```

*Declared by:*
 - [nix/nixos\.nix](../../../nix/nixos.nix)



## programs\.atria\.greeter\.renderer



How the greeter’s windows draw\. ` software ` is the default: it redraws only the damaged rectangle and loads no GL driver
(` docs/decisions/0044-software-renderer-by-default.md `)\. ` gpu ` sets ` ATRIA_RENDERER=gpu ` on the greeter’s runtime command
and on its config check\.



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
 - [nix/nixos\.nix](../../../nix/nixos.nix)



## programs\.atria\.greeter\.settings



Written as the greeter config’s ` settings.toml `: every key fills the property of the
config’s ` Settings ` global, and a table a struct-typed
property of ` Settings ` of its name, or else the exported global of its name\. The greeter runs as its own
user, so it doesn’t see a user’s settings\.



*Type:*
TOML value



*Default:*

```nix
{ }
```



*Example:*

```nix
{ theme.background = "#1d2021"; }

```

*Declared by:*
 - [nix/nixos\.nix](../../../nix/nixos.nix)



## programs\.atria\.greeter\.swayConfig



Lines appended to the greeter’s sway config, after the keyboard layout from
` services.xserver.xkb ` and before the command that starts the runtime: output scaling,
another layout, numlock, touchpad tap\.



*Type:*
strings concatenated with “\\n”



*Default:*

```nix
""
```



*Example:*

```nix
''
  output * scale 2
  input type:keyboard xkb_numlock enabled
''
```

*Declared by:*
 - [nix/nixos\.nix](../../../nix/nixos.nix)



## programs\.atria\.lock\.methods



The lock’s authentication methods, each with a PAM service the module generates\. ` password `, the typed method, is always there;
a config shows the others through ` Lock.methods `\. The names and flags reach ` settings.toml ` through ` lock.settings `
(` [atria.lock.methods.<name>] `); the module does not write the file, which belongs to the user’s config\.



*Type:*
attribute set of (submodule)



*Default:*

```nix
{ }
```



*Example:*

```nix
{
  fingerprint = { passive = true; pam.fprintAuth = true; };
  key = { label = "Security key"; passive = true; pam.u2f = { enable = true; settings.cue = true; }; };
}

```

*Declared by:*
 - [nix/nixos\.nix](../../../nix/nixos.nix)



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
 - [nix/nixos\.nix](../../../nix/nixos.nix)



## programs\.atria\.lock\.methods\.\<name>\.pam



Options of the method’s PAM service, ` security.pam.services.atria-lock ` for ` password ` and ` security.pam.services.atria-lock-<name> ` for
every other method\. The service has none of the factors NixOS enables system-wide (` services.fprintd.enable `,
` security.pam.u2f.enable `, …) unless this turns them on, and ends in ` pam_deny `\.



*Type:*
module



*Default:*

```nix
{ }
```



*Example:*

```nix
{ fprintAuth = true; }
```

*Declared by:*
 - [nix/nixos\.nix](../../../nix/nixos.nix)



## programs\.atria\.lock\.methods\.\<name>\.passive



Whether the method runs without typed text (a fingerprint reader, a camera, a security key): its conversation starts
while the session is locked, beside the password, and its success unlocks\. A passive stack has no ` pam_unix `, no
` pam_faillock ` and answers every question with an error\. Exactly one method is not passive: ` password `\.



*Type:*
boolean



*Default:*

```nix
false
```

*Declared by:*
 - [nix/nixos\.nix](../../../nix/nixos.nix)



## programs\.atria\.lock\.settings



The methods as the ` atria.lock ` table of the user’s ` settings.toml `: set it as ` programs.atria.settings ` of home-manager
(` osConfig.programs.atria.lock.settings `), or copy it into the config’s own file\.



*Type:*
attribute set of anything *(read only)*



*Default:*
the ` atria.lock ` table of ` settings.toml ` that names ` lock.methods `



*Example:*

```nix
{ atria.lock.methods.password = { }; }
```

*Declared by:*
 - [nix/nixos\.nix](../../../nix/nixos.nix)



## programs\.atria\.pad\.enable



Whether to give the seat’s active user read access to game controllers, for the controller wheel\.

Desktop mode of the wheel (the sticks move the pointer, the D-pad types arrow keys) needs nothing more: it uses
Wayland’s virtual pointer and keyboard, which reach this compositor’s seat only, and a compositor without them
leaves desktop mode off\.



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
 - [nix/nixos\.nix](../../../nix/nixos.nix)



## programs\.atria\.pinentry\.enable



Whether to enable the shell as gpg-agent’s pinentry: sets ` programs.gnupg.agent.pinentryPackage ` to ` pinentry-atria `, which asks the
running shell’s ` Pinentry ` global (` examples/features/pinentry/pinentry.slint `)\. SSH passphrases asked through gpg-agent’s SSH
support (` programs.gnupg.agent.enableSSHSupport `) use the same pinentry; ` ssh-agent `’s own and ` SSH_ASKPASS ` don’t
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
 - [nix/nixos\.nix](../../../nix/nixos.nix)



## programs\.atria\.pinentry\.fallback



A pinentry to run when no shell is running or none of its windows shows requests (a console login, a crashed
shell)\. With ` null `, such a request is cancelled, which gpg reports as an aborted operation\.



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
 - [nix/nixos\.nix](../../../nix/nixos.nix)



## programs\.atria\.screencastChooser\.enable



Whether to enable the shell as xdg-desktop-portal-wlr’s screen-share chooser: its ` chooser_cmd ` runs ` atria msg call screencast-chooser `,
which the config’s ` screencast-chooser ` handler answers (` examples/features/chooser/chooser.slint `)\. Needs ` xdg.portal.wlr.enable `, and
declines the share while no shell runs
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
 - [nix/nixos\.nix](../../../nix/nixos.nix)


