//! `LaunchSearch`: the installed applications and a config's own items in one ranked list. It owns
//! the view types its `.slint` file is generated from and the ranking; the applications and the
//! launch counts are the [`Applications`](crate::Applications) service's.

use std::cell::RefCell;
use std::cmp::Ordering;

use atria_core::definition::{
    Action, Context, FunctionOver, Project, PropertyId, Query, Shape, View,
};
use atria_core::fuzzy::{self, Tier, lowered, tier};
use nucleo_matcher::pattern::Pattern;

use crate::application::Application;
use crate::history::{self, History};
use crate::search::{Searcher, frecency, frecency_of};
use crate::service::APPLICATIONS_SOURCE;
use crate::{ApplicationsState, ApplicationsView};

/// A row of a launcher: an installed application, or an item of the config's own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Shape)]
pub struct LaunchSearchItem {
    /// `applications` for desktop entries; the config's own name for its items, such as `code`.
    pub source: String,
    /// The desktop file id, or the config's id (a project's path); what `Applications.launch` or
    /// the config's own start takes.
    pub id: String,
    /// What a match counts most.
    pub title: String,
    /// Counts less: an application's generic name, or its comment without one; a path.
    pub detail: String,
    /// A theme name or a path, for `Icons`; empty when none.
    pub icon: String,
    /// Counts least; space-separated.
    pub keywords: String,
    /// In answers: how often it was started. An application's count is `Applications`'; an
    /// item's is the number of `record-launch` calls.
    pub launches: u32,
}

/// The applications and the config's own items, ranked for a text.
///
/// A launcher that mixes sources is the config's to build; this is the one list to rank them in,
/// so the config doesn't have to. Nothing is read until a counting window wants the
/// applications: one that calls `search` does, as one that reads `Applications.applications` or
/// calls `Applications.search` does (the two together are one read).
///
/// `search-items` ranks `items` alone and doesn't want the applications read: a launcher view of
/// the config's own kinds, such as emoji or session actions, doesn't pay for the desktop entries.
///
/// `search` is for a binding over a text field, `LaunchSearch.search(field.text, projects, 8)`: it
/// is answered at once, from the applications as last read, and ranks them together with `items`
/// by the title first (an exact match, then a prefix, then the start of a word) and then by the
/// fuzzy match over the title, the detail and the keywords. `Applications.search` ranks the
/// applications the same way.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(global = "LaunchSearch")]
pub struct LaunchSearchView {}

impl Project<ApplicationsState> for LaunchSearchView {
    fn project(_state: &ApplicationsState, (): &()) -> Self {
        Self {}
    }
}

/// Counts a start of an item of the config's own for the ranking: it moves up for the same
/// text, as a launched application does. The count is kept in the state directory
/// (`launches.json`). Applications are counted by `Applications.launch`: `record-launch` with the
/// source `applications` does nothing.
#[derive(Debug, Action)]
#[action(command)]
pub struct RecordLaunch {
    /// The item's `source`.
    pub source: String,
    /// The item's `id`.
    pub item_id: String,
}

/// The applications (as items with the source `applications`) and `items`, ranked for `text`,
/// best first, at most `limit` of them. By the title, case-insensitively: an exact match, then
/// a prefix, then a word that starts with the text, then the fuzzy match over title, detail and
/// keywords (as `Applications.search` weighs them). Within a tier, the match and how often and
/// how lately an item was started decide, then the title. An empty `text` lists all, the most
/// started first. Every word of `text` has to match some field.
#[derive(Debug, Clone, PartialEq, Eq, Query)]
#[query(answer = Vec<LaunchSearchItem>)]
pub(crate) struct Search {
    /// What the user typed.
    pub text: String,
    /// The config's own items.
    pub items: Vec<LaunchSearchItem>,
    /// How many to return at most; 0 for all.
    pub limit: i32,
}

/// `items` alone, ranked for `text` as `search` ranks them: best first, at most `limit` of them
/// (0 for all). The applications aren't in the list, and a call of this doesn't want them read.
#[derive(Debug, Clone, PartialEq, Eq, Query)]
#[query(answer = Vec<LaunchSearchItem>)]
pub(crate) struct SearchItems {
    /// What the user typed.
    pub text: String,
    /// The config's own items.
    pub items: Vec<LaunchSearchItem>,
    /// How many to return at most; 0 for all.
    pub limit: i32,
}

/// What `LaunchSearch.search` keeps between calls: the matcher's buffers.
#[derive(Debug, Default)]
pub struct LaunchContext {
    ranker: RefCell<Ranker>,
}

impl Context for LaunchContext {}

impl FunctionOver<ApplicationsState, LaunchContext> for Search {
    const READS: &'static [PropertyId] = &[ApplicationsView::APPLICATIONS];

    fn answer_over(
        &self,
        state: &ApplicationsState,
        context: &LaunchContext,
    ) -> Vec<LaunchSearchItem> {
        let limit = usize::try_from(self.limit).unwrap_or_default();
        context
            .ranker
            .borrow_mut()
            .rank(state, &self.items, &self.text, limit, history::now())
    }
}

impl FunctionOver<ApplicationsState, LaunchContext> for SearchItems {
    fn answer_over(
        &self,
        state: &ApplicationsState,
        context: &LaunchContext,
    ) -> Vec<LaunchSearchItem> {
        let limit = usize::try_from(self.limit).unwrap_or_default();
        context.ranker.borrow_mut().rank_items(
            state,
            &self.items,
            &self.text,
            limit,
            history::now(),
        )
    }
}

/// Something to rank, by reference to where it lives.
pub(crate) enum Candidate<'a> {
    Application(&'a Application),
    Item(&'a LaunchSearchItem),
}

/// The one ranking of `Applications.search` and `LaunchSearch.search`.
#[derive(Debug, Default)]
pub(crate) struct Ranker {
    searcher: Searcher,
    buffer: Vec<char>,
}

impl Ranker {
    fn rank(
        &mut self,
        state: &ApplicationsState,
        items: &[LaunchSearchItem],
        text: &str,
        limit: usize,
        now: i64,
    ) -> Vec<LaunchSearchItem> {
        let found = self
            .ranked(state, &state.applications, items, text, now)
            .into_iter()
            .map(|candidate| candidate.item(&state.items));
        first(found, limit)
    }

    /// `items` alone, ranked as [`Self::rank`] ranks them with the applications.
    fn rank_items(
        &mut self,
        state: &ApplicationsState,
        items: &[LaunchSearchItem],
        text: &str,
        limit: usize,
        now: i64,
    ) -> Vec<LaunchSearchItem> {
        let found = self
            .ranked(state, &[], items, text, now)
            .into_iter()
            .map(|candidate| candidate.item(&state.items));
        first(found, limit)
    }

    /// The applications that match `text`, best first, at most `limit` of them (0: all).
    pub(crate) fn applications<'a>(
        &mut self,
        state: &'a ApplicationsState,
        text: &str,
        limit: usize,
        now: i64,
    ) -> Vec<&'a Application> {
        let found = self
            .ranked(state, &state.applications, &[], text, now)
            .into_iter()
            .filter_map(|candidate| match candidate {
                Candidate::Application(application) => Some(application),
                Candidate::Item(_) => None,
            });
        first(found, limit)
    }

    /// Every match among `applications` and `items`, best first.
    fn ranked<'a>(
        &mut self,
        state: &ApplicationsState,
        applications: &'a [Application],
        items: &'a [LaunchSearchItem],
        text: &str,
        now: i64,
    ) -> Vec<Candidate<'a>> {
        let text = text.trim();
        let pattern = fuzzy::pattern(text);
        let applications = applications.iter().map(Candidate::Application);
        let own = items.iter().map(Candidate::Item);
        let mut ranked: Vec<(Tier, f64, Candidate<'a>)> = applications
            .chain(own)
            .filter_map(|candidate| {
                let fuzzy = if pattern.atoms.is_empty() {
                    Some(0.0)
                } else {
                    self.fuzzy(&pattern, &candidate)
                };
                let tier = if pattern.atoms.is_empty() {
                    Tier::Fuzzy
                } else {
                    tier(candidate.title(), text)
                };
                // a title that matches in a tier is listed even where the fuzzy match, which has
                // its own rules for spaces and symbols, wouldn't
                if fuzzy.is_none() && tier == Tier::Fuzzy {
                    return None;
                }
                let boost = candidate.frecency(&state.items, now);
                Some((tier, fuzzy.unwrap_or(0.0) + boost, candidate))
            })
            .collect();
        ranked.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| right.1.total_cmp(&left.1))
                .then_with(|| compare_titles(left.2.title(), right.2.title()))
        });
        ranked
            .into_iter()
            .map(|(_tier, _score, candidate)| candidate)
            .collect()
    }

    fn fuzzy(&mut self, pattern: &Pattern, candidate: &Candidate<'_>) -> Option<f64> {
        match candidate {
            Candidate::Application(application) => self.searcher.fuzzy(pattern, application),
            Candidate::Item(item) => self.searcher.fuzzy_text(
                pattern,
                &item.title,
                &item.detail,
                &item.keywords,
                &mut self.buffer,
            ),
        }
    }
}

fn compare_titles(left: &str, right: &str) -> Ordering {
    lowered(left).cmp(lowered(right))
}

/// The first `limit` of `found`; 0 is all.
fn first<T>(found: impl Iterator<Item = T>, limit: usize) -> Vec<T> {
    if limit == 0 {
        found.collect()
    } else {
        found.take(limit).collect()
    }
}

impl Candidate<'_> {
    fn title(&self) -> &str {
        match self {
            Candidate::Application(application) => &application.name,
            Candidate::Item(item) => &item.title,
        }
    }

    fn launches(&self, items: &History) -> (u32, i64) {
        match self {
            Candidate::Application(application) => (application.launches, application.last_launch),
            Candidate::Item(item) => items.launches_of(&history::item_key(&item.source, &item.id)),
        }
    }

    fn frecency(&self, items: &History, now: i64) -> f64 {
        match self {
            Candidate::Application(application) => frecency(application, now),
            Candidate::Item(_) => {
                let (launches, last) = self.launches(items);
                frecency_of(launches, last, now)
            }
        }
    }

    fn item(&self, items: &History) -> LaunchSearchItem {
        match self {
            Candidate::Application(application) => LaunchSearchItem {
                source: APPLICATIONS_SOURCE.to_owned(),
                id: application.id.clone(),
                title: application.name.clone(),
                detail: if application.generic_name.is_empty() {
                    application.comment.clone()
                } else {
                    application.generic_name.clone()
                },
                icon: application.icon.clone(),
                keywords: String::new(),
                launches: application.launches,
            },
            Candidate::Item(item) => LaunchSearchItem {
                launches: self.launches(items).0,
                ..(*item).clone()
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;

    fn application(id: &str, name: &str) -> Application {
        Application {
            id: id.to_owned(),
            name: name.to_owned(),
            exec: id.to_owned(),
            ..Application::default()
        }
        .indexed(&[])
    }

    fn item(source: &str, id: &str, title: &str) -> LaunchSearchItem {
        LaunchSearchItem {
            source: source.to_owned(),
            id: id.to_owned(),
            title: title.to_owned(),
            ..LaunchSearchItem::default()
        }
    }

    fn state(applications: Vec<Application>) -> ApplicationsState {
        ApplicationsState {
            applications,
            ..ApplicationsState::default()
        }
    }

    fn ranked(
        state: &ApplicationsState,
        items: &[LaunchSearchItem],
        text: &str,
        limit: usize,
    ) -> Vec<String> {
        Ranker::default()
            .rank(state, items, text, limit, NOW)
            .into_iter()
            .map(|row| format!("{}:{}", row.source, row.id))
            .collect()
    }

    #[test]
    fn a_better_title_beats_a_better_fuzzy_match_across_sources() {
        let state = state(vec![application("gparted.desktop", "GParted")]);
        let items = [item("code", "/p/platform_trunk", "platform_trunk")];
        assert_eq!(
            ranked(&state, &items, "trunk", 0),
            ["code:/p/platform_trunk"]
        );
        // both match "gp": the prefix beats the fuzzy match
        let items = [
            item("code", "gp-tools", "tools gp-x"),
            item("code", "gpx", "GPX viewer"),
        ];
        assert_eq!(
            ranked(&state, &items, "gp", 0),
            ["applications:gparted.desktop", "code:gpx", "code:gp-tools"]
        );
    }

    #[test]
    fn exact_then_prefix_then_word_prefix_then_fuzzy() {
        let state = state(vec![
            application("a", "Trunk Tools"),
            application("b", "Platform Trunk"),
            application("c", "Trunk"),
            application("d", "Tribal Rune Kit"),
        ]);
        assert_eq!(
            ranked(&state, &[], "trunk", 0),
            [
                "applications:c",
                "applications:a",
                "applications:b",
                "applications:d"
            ]
        );
    }

    #[test]
    fn within_a_tier_a_start_counts_and_then_the_title_decides() {
        let mut firefox = application("fox", "Firefox Developer");
        let state_plain = state(vec![firefox.clone()]);
        let items = [
            item("code", "x", "firefox-profiles"),
            item("code", "y", "Firefox Alpha"),
        ];
        // equal tier and equal match: by title
        assert_eq!(
            ranked(&state_plain, &items, "firefox", 0),
            ["code:y", "applications:fox", "code:x"]
        );
        // a counted start of an item moves it up
        let mut counted = state_plain.clone();
        counted
            .items
            .record(&history::item_key("code", "x"), NOW - DAY);
        assert_eq!(
            ranked(&counted, &items, "firefox", 0),
            ["code:x", "code:y", "applications:fox"]
        );
        // and so does an application's own count
        firefox.launches = 9;
        firefox.last_launch = NOW;
        let state = state_with(firefox);
        assert_eq!(ranked(&state, &items, "firefox", 0)[0], "applications:fox");
    }

    fn state_with(application: Application) -> ApplicationsState {
        state(vec![application])
    }

    #[test]
    fn an_item_is_counted_by_source_and_id() {
        let mut counted = state(vec![]);
        counted.items.record(&history::item_key("code", "p"), NOW);
        let items = [item("code", "p", "Same"), item("other", "p", "Same")];
        let answer = Ranker::default().rank(&counted, &items, "", 0, NOW);
        assert_eq!(
            answer
                .iter()
                .map(|row| (row.source.as_str(), row.launches))
                .collect::<Vec<_>>(),
            [("code", 1), ("other", 0)]
        );
    }

    #[test]
    fn an_empty_text_lists_everything_by_launches_then_title() {
        let mut counted = state(vec![application("b", "Beta"), application("a", "alpha")]);
        counted.items.record(&history::item_key("code", "z"), NOW);
        let items = [item("code", "z", "Zed"), item("code", "c", "Charlie")];
        assert_eq!(
            ranked(&counted, &items, "  ", 0),
            ["code:z", "applications:a", "applications:b", "code:c"]
        );
        assert_eq!(ranked(&counted, &items, "", 2).len(), 2);
    }

    #[test]
    fn words_and_fields_are_matched_and_non_matches_are_left_out() {
        let state = state(vec![application("code", "Visual Studio Code")]);
        let mut project = item("code", "/p", "platform");
        project.detail = "/home/user/work/platform".to_owned();
        project.keywords = "rust slint".to_owned();
        let items = [project];
        assert_eq!(ranked(&state, &items, "slint", 0), ["code:/p"]);
        assert_eq!(
            ranked(&state, &items, "rust slint", 0),
            ["code:/p"],
            "two words that are two keywords"
        );
        assert_eq!(ranked(&state, &items, "work plat", 0), ["code:/p"]);
        assert_eq!(ranked(&state, &items, "vis code", 0), ["applications:code"]);
        assert_eq!(ranked(&state, &items, "zzzz", 0), Vec::<String>::new());
    }

    #[test]
    fn applications_search_ranks_a_text_as_launch_search_does() {
        let mut launched = application("photo", "Photo Edit");
        launched.launches = 5;
        launched.last_launch = history::now();
        let state = state(vec![launched, application("notes", "Edit Notes")]);
        let by_launch_search = Search {
            text: "edit".to_owned(),
            items: Vec::new(),
            limit: 0,
        }
        .answer_over(&state, &LaunchContext::default())
        .into_iter()
        .map(|row| row.id)
        .collect::<Vec<_>>();
        let by_applications = crate::view::Search {
            text: "edit".to_owned(),
            limit: 0,
        }
        .answer_over(&state, &crate::SearchContext::default())
        .into_iter()
        .map(|row| row.id)
        .collect::<Vec<_>>();
        // the prefix tier before the launched word start
        assert_eq!(by_launch_search, ["notes", "photo"]);
        assert_eq!(by_applications, by_launch_search);
    }

    #[test]
    fn items_alone_rank_as_they_do_with_the_applications() {
        let mut counted = state(vec![application("fox", "Firefox Tools")]);
        counted
            .items
            .record(&history::item_key("code", "b"), NOW - DAY);
        let items = [
            item("code", "a", "Firefox Alpha"),
            item("code", "b", "Firefox Beta"),
            item("code", "c", "Other"),
        ];
        let alone = Ranker::default().rank_items(&counted, &items, "firefox", 0, NOW);
        let with = Ranker::default().rank(&counted, &items, "firefox", 0, NOW);
        assert_eq!(
            alone.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            ["b", "a"]
        );
        assert_eq!(
            with.into_iter()
                .filter(|row| row.source != APPLICATIONS_SOURCE)
                .collect::<Vec<_>>(),
            alone
        );
        assert_eq!(
            Ranker::default()
                .rank_items(&counted, &items, "", 1, NOW)
                .len(),
            1
        );
    }

    #[test]
    fn a_limit_caps_the_answer() {
        let state = state(vec![
            application("a", "Edit one"),
            application("b", "Edit two"),
        ]);
        let items = [item("c", "x", "Edit three")];
        assert_eq!(ranked(&state, &items, "edit", 2).len(), 2);
        assert_eq!(ranked(&state, &items, "edit", 0).len(), 3);
    }

    #[test]
    fn an_application_row_carries_its_desktop_entry() {
        let mut app = application("fox.desktop", "Firefox");
        app.generic_name = "Web Browser".to_owned();
        app.icon = "firefox".to_owned();
        app.launches = 4;
        let answer = Ranker::default().rank(&state(vec![app]), &[], "", 0, NOW);
        assert_eq!(
            answer,
            [LaunchSearchItem {
                source: "applications".to_owned(),
                id: "fox.desktop".to_owned(),
                title: "Firefox".to_owned(),
                detail: "Web Browser".to_owned(),
                icon: "firefox".to_owned(),
                keywords: String::new(),
                launches: 4,
            }]
        );
    }

    /// 500 applications: the load of the timing tests.
    fn timed_applications() -> Vec<Application> {
        let words = [
            "Firefox",
            "Terminal",
            "Editor",
            "Calculator",
            "Browser",
            "Player",
        ];
        (0..500)
            .map(|number| {
                let first = words[number % words.len()];
                let second = words[(number / words.len()) % words.len()];
                let mut app = application(
                    &format!("org.example.{first}{second}{number}.desktop"),
                    &format!("{first} {second} {number}"),
                );
                app.generic_name = format!("{second} application");
                app.comment = format!("Does {first} things with {second} for everyone");
                app.indexed(&[format!("{first}-keyword")])
            })
            .collect()
    }

    /// A rough timing, printed with `--nocapture`: the assertion only guards against a search that
    /// is far off the budget of a binding.
    #[test]
    fn five_hundred_applications_and_a_hundred_items_are_ranked_quickly() {
        let applications = timed_applications();
        let items: Vec<LaunchSearchItem> = (0..100)
            .map(|number| LaunchSearchItem {
                detail: format!("/home/user/projects/work/project_{number}"),
                keywords: "rust slint".to_owned(),
                ..item(
                    "code",
                    &format!("/p/{number}"),
                    &format!("project_{number}"),
                )
            })
            .collect();
        let state = state(applications);
        let mut ranker = Ranker::default();
        ranker.rank(&state, &items, "warm", 8, NOW);
        let texts = ["f", "fir", "firefox", "proj 4", "calc", "xyz"];
        let rounds: u32 = 20;
        // the fastest round: a machine busy with other builds slows some rounds, not all
        let fastest = (0..rounds)
            .map(|_round| {
                let started = Instant::now();
                for text in texts {
                    ranker.rank(&state, &items, text, 8, NOW);
                }
                started.elapsed()
            })
            .min()
            .unwrap_or_default();
        let each = fastest / u32::try_from(texts.len()).unwrap();
        eprintln!("ranking 500 applications and 100 items: {each:?} per search");
        // a debug build takes about 3 ms on a quiet machine and more under a loaded one; a slip in
        // the order of growth is far over either budget
        let budget_ms = if cfg!(debug_assertions) { 15 } else { 5 };
        assert!(each.as_millis() < budget_ms, "{each:?}");
    }

    /// As noctria's `/emo` and a launcher with `limit` 0 call it: 500 applications and 448 items,
    /// every match returned, then the answer as the values a config sees. Printed with
    /// `--nocapture`; the assertion guards the order of magnitude, a frame being 16 ms.
    #[test]
    fn every_match_of_five_hundred_applications_and_448_items_is_answered_quickly() {
        let items: Vec<LaunchSearchItem> = (0..448)
            .map(|number| LaunchSearchItem {
                keywords: format!("smile happy face {number}"),
                ..item(
                    "emoji",
                    &format!("e{number}"),
                    &format!("grinning face {number}"),
                )
            })
            .collect();
        let state = state(timed_applications());
        let mut ranker = Ranker::default();
        let mut answers = 0;
        let mut time = |label: &str, work: &mut dyn FnMut() -> usize| {
            work();
            let rounds: u32 = 20;
            let fastest = (0..rounds)
                .map(|_round| {
                    let started = Instant::now();
                    answers = work();
                    started.elapsed()
                })
                .min()
                .unwrap_or_default();
            eprintln!("{label}: {fastest:?}, {answers} rows");
            fastest
        };
        let texts = ["f", "fir", "face 4", "xyz", ""];
        let mut worst = std::time::Duration::ZERO;
        for text in texts {
            let listed = time(&format!("rank {text:?}, limit 0"), &mut || {
                ranker.rank(&state, &items, text, 0, NOW).len()
            });
            let converted = time(&format!("rank and convert {text:?}, limit 0"), &mut || {
                let rows = ranker.rank(&state, &items, text, 0, NOW);
                rows.iter().map(Shape::to_value).collect::<Vec<_>>().len()
            });
            worst = worst.max(listed).max(converted);
        }
        let arguments = time("the items as a call's arguments, 448", &mut || {
            items
                .iter()
                .filter_map(|row| LaunchSearchItem::from_value(&row.to_value()))
                .count()
        });
        // a debug build is several times slower than a release one
        let budget_ms = if cfg!(debug_assertions) { 40 } else { 8 };
        assert!(worst.max(arguments).as_millis() < budget_ms, "{worst:?}");
    }
}
