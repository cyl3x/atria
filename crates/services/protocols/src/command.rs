//! What the actor sends the compositor connection: the requests that act on a bound protocol.

use std::path::PathBuf;

use atria_core::actor::Failure;

use crate::outputs::OutputChange;
use crate::state::{
    CaptureFailureReason, EntryId, OutputFailureReason, OutputId, Region, Text, ToplevelId,
    WorkspaceId,
};

/// A request for the connection. The ones for a protocol that isn't bound are dropped.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Command {
    /// Gives the window the keyboard focus, and shows it if it is minimized.
    Activate(ToplevelId),
    /// Asks the window to close.
    Close(ToplevelId),
    /// Minimizes or restores the window.
    SetMinimized { id: ToplevelId, minimized: bool },
    /// Makes the window fullscreen on its output, or ends it.
    SetFullscreen { id: ToplevelId, fullscreen: bool },
    /// Asks the compositor to show the workspace.
    ActivateWorkspace(WorkspaceId),
    /// Stages one property of an output; the last change of a property wins.
    SetOutput { id: OutputId, change: OutputChange },
    /// Asks the compositor whether it would take the staged changes.
    TestOutputs,
    /// Tests the staged changes, then applies them as one transaction that is taken back
    /// unless confirmed within `confirm_within`; zero keeps them at once.
    ApplyOutputs { confirm_within: std::time::Duration },
    /// Keeps the outputs that wait for their confirmation.
    ConfirmOutputs,
    /// Takes back the outputs that wait for their confirmation, now.
    RevertOutputs,
    /// Drops the staged changes.
    DiscardOutputs,
    /// Makes the text the selection, until another client copies something.
    SetClipboardText(Text),
    /// Makes a history entry's text the selection.
    CopyEntry(EntryId),
    /// Pins or unpins a history entry.
    PinEntry { id: EntryId, pinned: bool },
    /// Drops a history entry, pinned or not.
    RemoveEntry(EntryId),
    /// Drops the unpinned history entries.
    ClearHistory,
    /// Writes the named still, or a region of it, to `path` as a PNG; `request` tells its end
    /// from the ends of the others.
    SaveStill {
        request: u64,
        name: String,
        path: PathBuf,
        region: Option<Region>,
    },
    /// Makes the named still, or a region of it, the selection as `image/png`; `request` tells
    /// its end from the ends of the others.
    CopyStill {
        request: u64,
        name: String,
        region: Option<Region>,
    },
    /// Drops the named still.
    DiscardStill(String),
    /// Moves the live sample to a square of `size` pixels centred on (`x`, `y`) in the pixels of
    /// the output `output`; kept while nothing reads the sample.
    SampleAt {
        output: String,
        x: i32,
        y: i32,
        size: i32,
    },
    /// Puts `text` into the field that wants input.
    CommitText(Text),
    /// Deletes text around the cursor in the field that wants input.
    DeleteSurrounding { before: u32, after: u32 },
    /// Presses the key a Slint key text names, until released.
    PressKey(Text),
    /// Releases the key a Slint key text names.
    ReleaseKey(Text),
}

/// How a call ended, as the service tells the attempt of the action.
pub(crate) type Outcome<R> = Result<(), Failure<R>>;

/// The end of a call that wasn't over when its request was sent.
#[derive(Debug)]
pub(crate) enum Ended {
    /// A capture of a still, which `request` named: the still is there, or why not.
    Capture {
        request: u64,
        outcome: Outcome<CaptureFailureReason>,
    },
    /// A save of the still, which `request` named.
    Save {
        request: u64,
        outcome: Outcome<CaptureFailureReason>,
    },
    /// A copy of the still to the clipboard, which `request` named.
    Copy {
        request: u64,
        outcome: Outcome<CaptureFailureReason>,
    },
    /// A test of the staged changes of the outputs.
    Test(Outcome<OutputFailureReason>),
    /// An apply of the staged changes of the outputs, ended when they are in effect.
    Apply(Outcome<OutputFailureReason>),
}
