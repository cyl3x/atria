# Editor setup

A config imports from `@atria`, a library the runtime embeds in its binary: the framework's names from `@atria/lib.slint` and each service's from a file of its own, such as `@atria/audio.slint`. An editor cannot see inside the binary, so it needs the library's files to offer completion, diagnostics, go to definition and hover. Slint's language server, `slint-lsp`, takes a *library path*: the name `atria` and the *directory* whose files answer to `@atria/…`.

## Where the library is

- **With the home-manager module,** it links the library into `~/.local/share/atria/ui`, so the directory is `~/.local/share/atria/ui`. It follows the package, so after an upgrade the editor sees the new library.
- **From the package by hand:** `share/atria/ui` inside the package's store path or install prefix.
- **From a checkout of the repository,** or any `atria` binary, write it with the binary, which holds the library, `lib.slint` and `lists.slint` among its files:

  ```sh
  atria docs --library ~/.local/share/atria/ui
  ```

  Run it again after a pull or an upgrade.

## VS Code

Install the Slint extension and map the library name in your settings (`settings.json`, user or workspace):

```json
{
  "slint.libraryPaths": {
    "atria": "/home/you/.local/share/atria/ui"
  }
}
```

Reload the window. Opening `shell.slint` shows no error under `import { ... } from "@atria/lib.slint"`.

## Other editors

Any editor with a language server client runs `slint-lsp` and passes the library with `-L`:

```sh
slint-lsp -L atria=$HOME/.local/share/atria/ui
```

In Neovim with `nvim-lspconfig`, for example:

```lua
require("lspconfig").slint_lsp.setup({
  cmd = { "slint-lsp", "-L", "atria=" .. vim.env.HOME .. "/.local/share/atria/ui" },
})
```

Helix, Emacs, Zed and others set the same command line in their language server settings. To check a config outside the editor, use `atria check`, which knows the library and your settings; `atria check --format short` prints the form a quickfix list or a problem matcher reads, with paths relative to the config directory: run it from there.

## The version that matches

The language server must be the Slint version atria is built with, because the library uses what that version understands. This repository is on Slint **1.19.0** (`slint-lsp --version` prints the server's). The repository's development shell provides a matching `slint-lsp`. If diagnostics or hover disagree with `atria check`, compare the two versions first.

atria compiles a config at Slint's edition 1.19: a child made by `if` or `for` counts toward its parent's size like any other. `atria check` and the runtime set the edition themselves and ignore a config's `slint-project.json`; the language server reads that file, and without an edition it uses the older rules and says "No edition is set". Put the same edition in the file in your config's directory (beside `shell.slint`, or at the workspace root):

```json
{ "edition": "1.19" }
```

This repository ships such a file at its root, for its examples.

## What you see on hover

The library's comments are the documentation: a `///` comment directly above a property, callback, function or struct field shows when you hover over a *use* of it in your config (`Audio.set-volume`, `Power.summary.level`), and the [reference pages](reference/library/README.md) are generated from the same comments, so the editor and the pages agree.

Enums are the exception: hovering an enum or one of its variants (`KeyboardFocus.exclusive`, `Layer.overlay`) shows nothing. Look the enum up in its reference page, which lists the values.

Diagnostics are the same as `atria check` reports for compile errors, but the check also verifies `settings.toml`, that every window inherits a window kind, and the [lints](lints.md), so run it before committing a config.
