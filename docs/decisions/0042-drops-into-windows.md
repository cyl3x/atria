# 0042. A window takes a drop and starts a drag through `wl_data_device`, and the content is read and written on the loop

Status: accepted

## Context

Slint's `DropArea` decides about a drag from its content (`can-drop` gets a `DropEvent` whose `data` is already there), and a compositor sends a drag's content through a pipe the source fills when asked. Between the two sit a source that writes slowly, never, without end or not valid text, and a drag that goes in and out of a window many times without being released. The other way, a `DragArea` offers data the compositor asks for only when a target wants it, from a press whose serial the compositor checks, and the target decides when the drag is over.

## Decision

- **A drag into a window** is the data device's `enter`, `motion`, `leave` and `drop`. The window is the one whose surface the drag entered (popups included). A drag enters no window while the session is locked or being locked, and a window that goes, a lock that starts or the next `enter` ends the drag in progress.
- **Types.** Text (`text/plain;charset=utf-8`, `UTF8_STRING`, `text/plain`) and a list of local files (`text/uri-list`). Other types are ignored; an offer with none of these is refused and nothing is read. Images are not taken.
- **The content is read once per enter**, at most two pipes, registered with the event loop as sources with a deadline (the loop's timeout takes the nearest one, so nothing runs at rest). Text is read up to 1 MiB and a list up to 64 KiB, each within a second, and must be valid UTF-8. A source that is slower, larger or bad is refused for this enter and not asked again by the motions that follow. A new `enter`, a `leave` and the end of the drag cancel the reads that wait.
- **A list of files** is taken whole or not at all: every entry is `file:///absolute/path` (or `file://localhost/…`), percent-decoded, with no query, fragment, other host, `..` segment or NUL; at most 512 entries of 4096 bytes. No path is looked at on disk. A rejected list falls back to the text of the offer.
- **Until the reads are done** the compositor is told nothing is accepted and Slint is told nothing: the first `can-drop` follows the content by a round trip. Then each motion is one `DropEvent` to the window (the position in its logical pixels, the proposed action from the source's actions without modifiers, since the compositor sends no keys during a drag), and what the window returns reaches the compositor only when it changes.
- **A drop** is dispatched to the window, and `finish` goes out only when the window returned an action and the compositor chose `copy` or `move`: any other `finish` is a protocol error that ends the connection. Otherwise the offer is destroyed and the source is cancelled.
- **Writing** a copy to a pipe is incremental too: a reader that doesn't drain at once is served as its pipe empties, for up to 10 s and at most 16 at a time, so a copy of more than the pipe holds (64 KiB) arrives whole.

- **A drag out of a window** starts when a `DragArea` crosses its drag threshold: `start_drag` of the window's adapter checks that the data has a text or an absolute path, the `DragArea` allows copy or move, the session isn't locked, no drag is under way or waits for its target, the seat has a data device (manager version 3) and the press that began the gesture is the only button down in this window. Otherwise Slint drags inside the window, as before. The request is carried out by the event loop before the next event, so the press's serial can't have gone stale.
- **What leaves.** Text (`text/plain;charset=utf-8`, `UTF8_STRING`, `text/plain`) and a list of absolute paths (`text/uri-list`: `file://`, percent-encoded, CRLF after each line), written to each target's pipe through the incremental writers of a copy: a payload that fits the pipe goes at once, a larger one as the pipe drains, within 10 s, for at most 16 targets at a time (the others see an empty pipe). Images are not offered. The `DragArea`'s icon is its `drag-image`, one `wl_shm` buffer of at most 256×256 pixels.
- **How it ends.** The compositor's events decide (`state/outgoing.rs`): the pointer leaving the window shows it took the start; a drop gives the target 10 s to finish; `dnd_finished` reports the action the compositor chose, a cancel reports `none`, and a start it rejects, with the button still down, goes on in the window. No drag lives longer than five minutes. A lock that starts, the pointer or touch going away and a window that is dropped end it as a cancel.
- **A window holds while its own drag is under way.** A hide that arrives meanwhile (`Shell.hide`, a toggle, IPC, `hide-after`, `shown-while`, a group, Escape) waits, the last request wins, and the window hides once when the drag has ended. A reload ends the drag. An output that goes doesn't: the drag lives on without its window.
- **Never `set_actions` on sctk's `DragSource`**: it sends the request twice, which wlroots answers by ending the connection. The source gets its actions where it is made.

## Consequences

- A `DropArea` sees content other programs offer, with `can-drop` only once the content is read. A config that decides on the content waits one to a few milliseconds for its first `can-drop`; a drag whose source is slow shows no hover.
- A `DragArea`'s text and paths now reach whatever program is under the pointer, not only the window they started in: a config must not put a secret in the data of a `DragArea`. No config that worked stops working: a drag can also leave its window now, and a window that drags stays shown until the drag ends.
- No native drag while the session is locked. A `DragArea` inside a popup may lose its popup when the drag starts, since the compositor may end the popup's grab: start drags from window content.
- No new statistics: the platform logs each read's start and end, and a drag's creation, start, drop and end, at `debug`.
- The content of a drop is held by Slint's `DataTransfer`, which a config's Slint code can't read: the `DragData` global (`window.slint`, implemented in `bridge/drag_data.rs`) reads one into a `DragContent` (a text and paths) and builds one from it, with two pure functions the UI thread answers.

## Alternatives considered

- **Types before content**: a `DropArea` contract that hovers on the offered types and reads on drop. It changes Slint's `DropEvent` and every config's `can-drop`; the carried patch series would grow for a gain of milliseconds.
- **A read on the UI thread**, as a paste does: a source that never writes would stop the shell for the bound at every enter.
- **A thread per read or write**: pipes and a deadline on the loop do the same with no thread; the writers of a drag out are the copy's.
- **Images in either direction**: a decode on the UI thread, or an encode on request, for a gain no config needs yet. They go in a later decision if one does.
- **Waiting for a drag in the window's own hide** instead of in the framework's: the platform doesn't know why a window hides, and the framework's one funnel for every hide holds the rule once.
