//! What the `Applications` global shows, asks and answers: the types its `.slint` file is
//! generated from, the search a binding calls, and the projection from the published
//! [`ApplicationsState`].

use std::cell::RefCell;

use atria_core::definition::{
    Action, Context, FunctionOver, Project, PropertyId, Query, Shape, View,
};

use crate::ApplicationsState;
use crate::application::{Action as EntryAction, Application};
use crate::history;
use crate::launch::Ranker;

/// An installed application, from its desktop entry.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct ApplicationEntry {
    /// The desktop file id, such as `firefox.desktop`; what `launch` takes.
    pub id: String,
    /// The name, in the user's language where the entry has it.
    pub name: String,
    /// What kind of application it is, such as "Web Browser"; empty without one.
    pub generic_name: String,
    /// A line about it; empty without one.
    pub comment: String,
    /// The icon as the entry names it: an icon theme name, or an absolute path to a picture; empty
    /// without one. `Icons.app-icon(entry.id, size)` shows either; `Icons.icon` takes names only.
    pub icon: String,
    /// Whether it runs in a terminal.
    pub terminal: bool,
    /// The desktop entry's `Categories`, such as `Utility` and `TextEditor`, in the entry's order;
    /// empty without any. The names are the specification's, not translated.
    pub categories: Vec<String>,
    /// The extra things it offers, such as "New Window", in the entry's order.
    pub actions: Vec<ApplicationAction>,
    /// How often it was launched through the shell.
    pub launches: u32,
}

/// An extra thing an application offers.
#[derive(Debug, Clone, Default, PartialEq, Shape)]
pub struct ApplicationAction {
    /// What `launch` takes as its action; unique within the application.
    pub id: String,
    /// The name, in the user's language where the entry has it.
    pub name: String,
}

/// The installed desktop applications, which can be searched and launched.
///
/// The applications come from the desktop entries in `$XDG_DATA_HOME/applications` and the
/// `applications` directory of each of `$XDG_DATA_DIRS`. Entries that are hidden, that aren't for
/// this desktop (`OnlyShowIn`, `NotShowIn`), whose `TryExec` isn't installed, or that aren't
/// applications are left out. Nothing is read until a counting window wants the applications: one
/// that reads `applications` or calls `search` does. The directories are read each time that turns
/// on and followed while it stays on.
///
/// `search` is for a binding over a text field, `Applications.search(field.text, 8)`.
///
/// `entry-for` and `launch` don't need the list: a dock that shows its windows' applications asks
/// `Applications.entry-for(window.app-id)` and calls `launch` without wanting every application
/// in every window.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(global = "Applications")]
pub struct ApplicationsView {
    /// Every application, ordered by name without regard to case. Rows are keyed by `id`. Empty
    /// until a counting window wants the applications for the first time; after that, as they
    /// were last read.
    #[view(key = id, watched, long)]
    pub applications: Vec<ApplicationEntry>,
}

impl Project<ApplicationsState> for ApplicationsView {
    fn project(state: &ApplicationsState, (): &()) -> Self {
        Self {
            applications: state.applications.iter().map(entry).collect(),
        }
    }
}

/// Starts the application `application-id`, an `id` of `Applications.applications`, or its action
/// `action-id`, an `id` of its `actions` (empty for the application itself). It starts outside the
/// shell's own process, so it outlives a restart, and the launch is counted. While no window wants
/// the applications, the one entry is read for the launch; while one does, the list is used. An
/// `application-id` that has no entry is ignored, as is a launch that fails (the log says why).
/// The application gets an xdg-activation token for the window that called, in
/// `XDG_ACTIVATION_TOKEN`, so the compositor places its first window where the user was and a
/// running application can raise its window.
#[derive(Debug, Action)]
#[action(command, activates)]
pub struct Launch {
    /// The application's `id`.
    pub application_id: String,
    /// The action's `id` from the application's `actions`; empty to start the application
    /// itself.
    pub action_id: String,
    /// The activation token the window got.
    #[action(token)]
    pub token: Option<String>,
}

/// The applications that match `text`, best first, at most `limit` of them (0 for all). By the
/// title first (an exact match, then a prefix, then the start of a word), then by the match and the
/// launches, then by the title. Every word of `text` has to match a name, generic name, keyword,
/// program name or comment (fuzzily: `ffx` finds Firefox), the name counting most and the comment
/// least; what was launched often and lately ranks higher. An empty `text` lists all, the most
/// launched first.
///
/// Answered from the applications as last read.
#[derive(Debug, Clone, PartialEq, Eq, Query)]
#[query(answer = Vec<ApplicationEntry>)]
pub(crate) struct Search {
    /// What the user typed.
    pub text: String,
    /// How many to return at most; 0 for all.
    pub limit: i32,
}

/// The desktop entry of the application whose windows carry `app-id`, a window's `app-id`, found
/// without the list of applications: the entry named after the id (also in lower case), else the
/// one whose `StartupWMClass` is the id in any case. `launches` is the shell's count. An entry with
/// an empty `id` while it is looked up, and when there is none, such as for an entry that is
/// `NoDisplay` or `Hidden`.
///
/// `Applications.entry-for(window.app-id).name` is the name of a window's application.
#[derive(Debug, Clone, PartialEq, Eq, Query)]
#[query(answer = ApplicationEntry)]
pub struct EntryFor {
    /// The window's app id.
    pub app_id: String,
}

/// What `Applications.search` keeps between calls: the matcher's buffers.
#[derive(Debug, Default)]
pub struct SearchContext {
    ranker: RefCell<Ranker>,
}

impl Context for SearchContext {}

impl FunctionOver<ApplicationsState, SearchContext> for Search {
    const READS: &'static [PropertyId] = &[ApplicationsView::APPLICATIONS];

    fn answer_over(
        &self,
        state: &ApplicationsState,
        context: &SearchContext,
    ) -> Vec<ApplicationEntry> {
        let limit = usize::try_from(self.limit).unwrap_or_default();
        context
            .ranker
            .borrow_mut()
            .applications(state, &self.text, limit, history::now())
            .into_iter()
            .map(entry)
            .collect()
    }
}

pub(crate) fn entry(application: &Application) -> ApplicationEntry {
    ApplicationEntry {
        id: application.id.clone(),
        name: application.name.clone(),
        generic_name: application.generic_name.clone(),
        comment: application.comment.clone(),
        icon: application.icon.clone(),
        terminal: application.terminal,
        categories: application.categories.clone(),
        actions: application.actions.iter().map(action).collect(),
        launches: application.launches,
    }
}

fn action(action: &EntryAction) -> ApplicationAction {
    ApplicationAction {
        id: action.id.clone(),
        name: action.name.clone(),
    }
}
