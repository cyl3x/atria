//! The applications service: the installed desktop applications, searchable and launchable, for
//! launchers. [`Applications`] publishes the applications as one [`ApplicationsState`]; the
//! crate also owns the `Applications` global of the `@atria` library ([`ApplicationsView`],
//! `ui/applications.slint`) and the `LaunchSearch` global over the same service
//! ([`LaunchSearchView`], `ui/launchsearch.slint`), which ranks the applications together with a
//! config's own items.
//!
//! # Notes
//!
//! - **The source:** desktop entries (the desktop entry specification) from
//!   `$XDG_DATA_HOME/applications` and every `$XDG_DATA_DIRS` entry's `applications`, parsed with
//!   `freedesktop-desktop-entry` without its gettext feature: the names are taken from the
//!   entry's own `Name[de]` keys for the first of `$LC_ALL`, `$LC_MESSAGES` and `$LANG`. The
//!   desktop file id is the path below `applications/` with `/` turned into `-`, and the first
//!   directory in precedence order wins for an id (an entry that is hidden still shadows the
//!   ones below it). Left out: another `Type` than `Application`, `NoDisplay`, `Hidden`,
//!   `OnlyShowIn` and `NotShowIn` against `$XDG_CURRENT_DESKTOP`, and a `TryExec` that isn't an
//!   executable on `PATH` (or at its absolute path). Reading is `std::fs` on the blocking pool.
//! - **When it reads:** only while a counting window wants the applications (reads
//!   `Applications.applications`, or calls one of the two
//!   `search` functions), and without polling. Each time that turns on, it reads every directory
//!   again: a NixOS profile switch replaces symlinks, which inotify on the resolved directories
//!   can't see. While it stays on, one `FileWatch` follows the directories (and the ones below
//!   them), and a burst of changes is one read after the directories were quiet for a moment.
//!   Off, the descriptor is closed and the list stays as it was last read.
//! - **Search** is a function over the state: it runs on the UI thread in the frame that asks,
//!   so it is a prepared index (a UTF-32 copy of each field, made when the entry is read) and a
//!   reused `nucleo-matcher`: about 0.2 ms for 500 entries. Every word has to match some field
//!   (not necessarily the same one); the name counts most, the comment least. A launch history
//!   adds up to 30 points (8 times `ln(1 + launches * 0.5^(days since last / 14))`), enough to
//!   decide between matches that are alike and never to carry one in the comment.
//! - **`LaunchSearch`** ranks the applications and the `items` a config passes (a script global's
//!   projects, say) in one list, on the UI thread like `Applications.search`: about 0.3 ms for 500
//!   applications and 100 items. By the title, case-insensitively, in tiers: an exact match, a
//!   prefix, a word that starts with the text, then the fuzzy match over title, detail and
//!   keywords with the applications' weights; within a tier the fuzzy score plus the frecency
//!   boost decides, then the title. Every source competes in the same tiers, so a tier outranks
//!   any score. An item's starts (`record-launch(source, id)`) are kept in `$XDG_STATE_HOME/atria/
//!   launches.json`, written and read like the application counts; `record-launch` with the source
//!   `applications` does nothing, since `Applications.launch` counts those. The two globals
//!   share one service: its state carries a `revision` that grows with the counts and with each
//!   read of the applications, and both searches run again at each new state.
//!   `search-items` ranks the items alone, so a call of it reads no desktop entry.
//! - **Entries by app id:** `Applications.entry-for` is a query: each app id a counting window's
//!   binding asks is looked up on the blocking pool without reading the list, the entry named
//!   after the id (also in lower case), else the one whose `StartupWMClass` is the id in any
//!   case, and its answer goes with the ask. The `StartupWMClass` index is
//!   built by the first id that needs it and again when a directory's resolved path or
//!   modification time differs from the one it was built at (checked at each lookup, as a
//!   profile switch on NixOS leaves every modification time as it was); the answers given from
//!   the old directories are asked again then.
//! - **Launching** expands the `Exec` line (quoting and the field codes of the specification:
//!   `%f %F %u %U` and the deprecated codes are dropped, since no file is passed; `%i` is `--icon
//!   <icon>`, `%c` the name, `%k` the entry's path), runs it in `Path`, inside a terminal for
//!   `Terminal=true`, through `atria_dbus::Launcher`, so each application has a scope of its own
//!   (`app-atria-<desktop file id>-<pid>.scope`, the id xdg-desktop-portal finds the application
//!   by) and outlives the shell. The terminal is `$TERMINAL -e`, else `xdg-terminal-exec` when
//!   it is in `PATH`, else the first of foot, alacritty, kitty, ghostty, wezterm, konsole,
//!   gnome-terminal and xterm that is, each with its own way of taking a command (foot and kitty
//!   plain arguments, `wezterm start --` and gnome-terminal `--`, the rest `-e`); a system with
//!   none fails the launch, which is logged. The window that called `launch` asks the compositor
//!   for an xdg-activation token first, which the application finds in `XDG_ACTIVATION_TOKEN`
//!   and `DESKTOP_STARTUP_ID`; without a token (no xdg-activation, no answer in 200 ms) it
//!   starts without one.
//! - **Launch counts** are kept in `$XDG_STATE_HOME/atria/applications.json`, written after
//!   each launch on the blocking pool (a file beside it, renamed over it, one write at a time)
//!   and read when the service starts; one that can't be read is logged and counts as empty.
//! - **Recovery:** a job that panics on the blocking pool, and inotify that can't be set up, are
//!   `Retry`; nothing is `Unavailable`, so the globals have no `available`.

mod application;
mod backends;
mod error;
mod exec;
mod history;
mod launch;
mod read;
mod search;
mod service;
mod starter;
mod view;

pub use application::{Action, Application, Invocation};
pub use backends::Backends;
pub use error::Error;
pub use launch::{LaunchContext, LaunchSearchItem, LaunchSearchView, RecordLaunch};
pub use service::{Applications, ApplicationsConfig, ApplicationsState, Lane};
pub use starter::{Recorded, Starter};
pub use view::{
    ApplicationAction, ApplicationEntry, ApplicationsView, EntryFor, Launch, SearchContext,
};
