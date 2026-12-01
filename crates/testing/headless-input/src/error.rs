//! The library's one error type.

use std::io;
use std::path::PathBuf;

use crate::SESSION_MARKER;

/// Why connecting to the session or sending input failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `ATRIA_TEST_HEADLESS` is unset or empty: this is not a headless session.
    #[error("{SESSION_MARKER} is not set: run inside the headless session, as `headless run …`")]
    NotInSession,
    /// A variable the display's address comes from is unset.
    #[error("{name} is not set")]
    MissingVariable {
        /// The variable.
        name: &'static str,
    },
    /// A path could not be resolved, which a missing display socket also causes.
    #[error("resolving {path}")]
    Resolve {
        /// The path.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The display socket lies neither inside the session's directory nor inside what its
    /// `runtime` link leads to.
    #[error("the display {socket} is outside the session in {session}")]
    OutsideSession {
        /// The resolved display socket.
        socket: PathBuf,
        /// The resolved session directory.
        session: PathBuf,
    },
    /// No keysym has this name.
    #[error("unknown keysym {name:?}")]
    UnknownKeysym {
        /// The name as given.
        name: String,
    },
    /// The keysym exists, but no key of the keymap's first layout produces it without modifiers.
    #[error("no key of the keymap's first layout produces {name} without modifiers")]
    NoKey {
        /// The name as given.
        name: String,
    },
    /// Neither a key nor Shift and a key of the keymap's first layout produces the character.
    #[error("no key of the keymap's first layout types {character:?}")]
    NoKeyForCharacter {
        /// The character.
        character: char,
    },
    /// A chord is empty or has an empty part, as in `Super++` or `+a`.
    #[error("{chord:?} is not a chord: modifiers and a key joined by `+`")]
    BadChord {
        /// The chord as given.
        chord: String,
    },
    /// The us keymap does not compile.
    #[error("compiling the us keymap")]
    Keymap,
    /// The keymap could not be handed to the compositor.
    #[error("writing the keymap for the compositor")]
    KeymapFile {
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The display socket does not accept a connection.
    #[error("connecting to {socket}")]
    Connect {
        /// The socket.
        socket: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The Wayland handshake failed.
    #[error("setting up the wayland connection")]
    Connection {
        /// Why.
        #[source]
        source: wayland_client::ConnectError,
    },
    /// The compositor's globals could not be listed.
    #[error("listing the compositor's globals")]
    Globals {
        /// Why.
        #[source]
        source: wayland_client::globals::GlobalError,
    },
    /// The compositor lacks a protocol the virtual devices need.
    #[error("the compositor offers no usable {interface}")]
    Bind {
        /// The protocol's interface.
        interface: &'static str,
        /// Why.
        #[source]
        source: wayland_client::globals::BindError,
    },
    /// The connection broke.
    #[error("talking to the compositor")]
    Dispatch {
        /// Why.
        #[source]
        source: wayland_client::DispatchError,
    },
    /// The compositor reports no output.
    #[error("the compositor reports no outputs")]
    NoOutputs,
    /// A pointer position is outside every output.
    #[error("move {x} {y} lies outside the output layout {layout}")]
    OutsideLayout {
        /// The requested x.
        x: i32,
        /// The requested y.
        y: i32,
        /// The layout's bounding box.
        layout: String,
    },
}
