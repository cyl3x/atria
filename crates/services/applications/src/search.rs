//! Searching the applications: a fuzzy match over what an entry says about itself, and a boost for
//! what the user launches often and lately.
//!
//! It runs on the UI thread while a binding is evaluated, so it reads the prepared index of each
//! application and allocates nothing per application.

use nucleo_matcher::pattern::Pattern;
use nucleo_matcher::{Matcher, Utf32Str};

use crate::application::Application;

/// How much a match in each field counts, against 1 for the name: a name says most about what a
/// user is after, a comment least.
pub(crate) const GENERIC_NAME: f64 = 0.6;
pub(crate) const KEYWORD: f64 = 0.6;
const PROGRAM: f64 = 0.6;
const COMMENT: f64 = 0.3;

/// Points per unit of the launch history's logarithm, and the most it adds: a nucleo score is
/// about 16 per matched character with bonuses, so a favourite wins between matches that are
/// alike and never against a match in the comment or a much better one.
const FRECENCY_POINTS: f64 = 8.0;
const FRECENCY_MAX: f64 = 30.0;
/// Launches count half as much for each this many days since the last one.
const HALF_LIFE_DAYS: f64 = 14.0;
const SECONDS_PER_DAY: f64 = 86_400.0;

/// Ranks applications against a text; holds the matcher's buffers between searches.
#[derive(Debug, Default)]
pub(crate) struct Searcher {
    matcher: Matcher,
}

impl Searcher {
    /// The applications that match `text`, best first, at most `limit` of them (0: all). Every
    /// word of `text` has to match some field of an application. An empty `text` matches all, the
    /// most used first. Ties keep the order of `applications`, which is by name. `now` is in
    /// seconds since the Unix epoch.
    pub(crate) fn search<'a>(
        &mut self,
        applications: &'a [Application],
        text: &str,
        limit: usize,
        now: i64,
    ) -> Vec<&'a Application> {
        let pattern = atria_core::fuzzy::pattern(text);
        let mut ranked: Vec<(f64, &Application)> = applications
            .iter()
            .filter_map(|application| {
                let fuzzy = if pattern.atoms.is_empty() {
                    0.0
                } else {
                    self.fuzzy(&pattern, application)?
                };
                Some((fuzzy + frecency(application, now), application))
            })
            .collect();
        ranked.sort_by(|left, right| right.0.total_cmp(&left.0));
        let found = ranked.into_iter().map(|(_score, application)| application);
        if limit == 0 {
            found.collect()
        } else {
            found.take(limit).collect()
        }
    }

    /// The score of something that has no prepared index, from its title, detail and keywords
    /// ([`scored`]); `None` when a word matches none of them. `buffer` holds the UTF-32 copy.
    pub(crate) fn fuzzy_text(
        &mut self,
        pattern: &Pattern,
        title: &str,
        detail: &str,
        keywords: &str,
        buffer: &mut Vec<char>,
    ) -> Option<f64> {
        scored(&mut self.matcher, pattern, |field| {
            field(Utf32Str::new(title, buffer), 1.0);
            field(Utf32Str::new(detail, buffer), GENERIC_NAME);
            for keyword in keywords.split_whitespace() {
                field(Utf32Str::new(keyword, buffer), KEYWORD);
            }
        })
    }

    /// The score of an application from its prepared index ([`scored`]); `None` when a word
    /// matches none of its fields.
    pub(crate) fn fuzzy(&mut self, pattern: &Pattern, application: &Application) -> Option<f64> {
        let index = &application.index;
        scored(&mut self.matcher, pattern, |field| {
            field(index.name.slice(..), 1.0);
            field(index.generic_name.slice(..), GENERIC_NAME);
            field(index.program.slice(..), PROGRAM);
            for keyword in &index.keywords {
                field(keyword.slice(..), KEYWORD);
            }
            field(index.comment.slice(..), COMMENT);
        })
    }
}

/// Scores `pattern` over the weighted fields `fields` hands out: each word counts its best
/// weighted score over the fields, every word has to match some field, and the words' scores add
/// up. A word with `!` in front must match none.
fn scored(
    matcher: &mut Matcher,
    pattern: &Pattern,
    mut fields: impl FnMut(&mut dyn FnMut(Utf32Str<'_>, f64)),
) -> Option<f64> {
    let mut total = 0.0;
    for atom in &pattern.atoms {
        let mut best: Option<f64> = None;
        let mut hit = false;
        fields(
            &mut |haystack, weight| match atom.score(haystack, matcher) {
                // a negative atom scores 0 where it doesn't match and none where it does
                Some(_) if atom.negative => {}
                None if atom.negative => hit = true,
                Some(score) => {
                    let weighted = f64::from(score) * weight;
                    best = Some(best.map_or(weighted, |best| best.max(weighted)));
                }
                None => {}
            },
        );
        if atom.negative {
            if hit {
                return None;
            }
        } else {
            total += best?;
        }
    }
    Some(total)
}

/// What the launch history adds to a score: it grows with the number of launches, and each
/// day since the last one counts for less.
pub(crate) fn frecency(application: &Application, now: i64) -> f64 {
    frecency_of(application.launches, application.last_launch, now)
}

/// [`frecency`] of anything launched `launches` times, the last at `last_launch`.
pub(crate) fn frecency_of(launches: u32, last_launch: i64, now: i64) -> f64 {
    if launches == 0 {
        return 0.0;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "an age in seconds is far below 2^53"
    )]
    let age_days = (now - last_launch).max(0) as f64 / SECONDS_PER_DAY;
    let weight = f64::from(launches) * 0.5_f64.powf(age_days / HALF_LIFE_DAYS);
    (FRECENCY_POINTS * weight.ln_1p()).min(FRECENCY_MAX)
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

    fn found(applications: &[Application], text: &str, limit: usize) -> Vec<String> {
        Searcher::default()
            .search(applications, text, limit, NOW)
            .into_iter()
            .map(|application| application.id.clone())
            .collect()
    }

    #[test]
    fn an_empty_text_lists_everything_in_the_given_order() {
        let applications = [application("b", "Beta"), application("a", "Alpha")];
        assert_eq!(found(&applications, "", 0), ["b", "a"]);
        assert_eq!(found(&applications, "  ", 1), ["b"]);
    }

    #[test]
    fn only_applications_that_match_are_listed() {
        let applications = [
            application("fox", "Firefox"),
            application("term", "Terminal"),
        ];
        assert_eq!(found(&applications, "fire", 0), ["fox"]);
        assert_eq!(found(&applications, "frfx", 0), ["fox"]);
        assert_eq!(found(&applications, "zzz", 0), Vec::<String>::new());
    }

    #[test]
    fn the_name_counts_more_than_the_generic_name_and_the_comment() {
        let mut by_comment = application("c", "Zeta");
        by_comment.comment = "Browse the web".to_owned();
        let mut by_generic = application("g", "Eta");
        by_generic.generic_name = "Web Browser".to_owned();
        let by_name = application("n", "Browser");
        let applications = [by_comment.indexed(&[]), by_generic.indexed(&[]), by_name];
        assert_eq!(found(&applications, "browser", 0), ["n", "g"]);
        assert_eq!(found(&applications, "browse", 0), ["n", "g", "c"]);
    }

    #[test]
    fn keywords_and_the_program_are_matched() {
        let mut calculator = application("calc", "Calculator");
        calculator.exec = "/usr/bin/gnome-calculator %U".to_owned();
        let calculator = calculator.indexed(&["arithmetic".to_owned()]);
        let applications = [calculator, application("x", "Other")];
        assert_eq!(found(&applications, "arithmetic", 0), ["calc"]);
        assert_eq!(found(&applications, "gnome-calc", 0), ["calc"]);
    }

    #[test]
    fn every_word_has_to_match() {
        let applications = [
            application("a", "Visual Studio Code"),
            application("b", "Visual Voice"),
        ];
        assert_eq!(found(&applications, "vis code", 0), ["a"]);
    }

    #[test]
    fn the_words_may_match_different_fields() {
        let mut browser = application("fox", "Firefox");
        browser.generic_name = "Web Browser".to_owned();
        let mut editor = application("code", "Visual Studio Code");
        editor.comment = "Code editing".to_owned();
        let applications = [
            browser.indexed(&["internet".to_owned()]),
            editor.indexed(&[]),
            application("mail", "Mail"),
        ];
        assert_eq!(found(&applications, "firefox web", 0), ["fox"]);
        assert_eq!(found(&applications, "internet browser", 0), ["fox"]);
        assert_eq!(found(&applications, "studio editing", 0), ["code"]);
        assert_eq!(
            found(&applications, "firefox editing", 0),
            Vec::<String>::new()
        );
        assert_eq!(found(&applications, "!web fire", 0), Vec::<String>::new());
        let mut without_mail = found(&applications, "!mail e", 0);
        without_mail.sort();
        assert_eq!(without_mail, ["code", "fox"]);
    }

    #[test]
    fn a_limit_caps_the_result() {
        let applications = [
            application("a", "Edit one"),
            application("b", "Edit two"),
            application("c", "Edit three"),
        ];
        assert_eq!(found(&applications, "edit", 2).len(), 2);
        assert_eq!(found(&applications, "edit", 0).len(), 3);
    }

    #[test]
    fn what_was_launched_ranks_first_between_equal_matches() {
        let mut launched = application("b", "Editor B");
        launched.launches = 3;
        launched.last_launch = NOW - DAY;
        let applications = [application("a", "Editor A"), launched];
        assert_eq!(found(&applications, "editor", 0), ["b", "a"]);
        assert_eq!(found(&applications, "", 0), ["b", "a"]);
    }

    #[test]
    fn a_recent_launch_counts_more_than_an_old_one() {
        let mut recent = application("a", "Editor A");
        recent.launches = 4;
        recent.last_launch = NOW - DAY;
        let mut old = application("b", "Editor B");
        old.launches = 4;
        old.last_launch = NOW - 120 * DAY;
        assert!(frecency(&recent, NOW) > frecency(&old, NOW));
        let applications = [old, recent];
        assert_eq!(found(&applications, "editor", 0), ["a", "b"]);
    }

    #[test]
    fn more_launches_count_more() {
        let mut few = application("a", "A");
        few.launches = 1;
        few.last_launch = NOW;
        let mut many = few.clone();
        many.launches = 30;
        assert!(frecency(&many, NOW) > frecency(&few, NOW));
        assert!(frecency(&few, NOW) > frecency(&Application::default(), NOW));
    }

    #[test]
    fn a_favourite_does_not_beat_a_much_better_match() {
        let mut favourite = application("fav", "Some Terminal Emulator");
        favourite.launches = 500;
        favourite.last_launch = NOW;
        let applications = [favourite, application("fox", "Firefox")];
        assert_eq!(found(&applications, "firefox", 0), ["fox"]);
        let mut by_comment = application("weak", "Zeta");
        by_comment.comment = "Fire fire fire".to_owned();
        by_comment.launches = 500;
        by_comment.last_launch = NOW;
        let applications = [by_comment.indexed(&[]), application("fire", "Firefox")];
        assert_eq!(found(&applications, "fire", 0), ["fire", "weak"]);
    }

    /// A rough timing, printed with `--nocapture`: the assertion only guards against a search that
    /// is far off the budget of a binding (well under a millisecond on a release build).
    #[test]
    fn five_hundred_applications_are_searched_quickly() {
        let words = [
            "Firefox",
            "Terminal",
            "Editor",
            "Calculator",
            "Browser",
            "Player",
            "Viewer",
            "Mail",
            "Photo",
            "Settings",
        ];
        let applications: Vec<Application> = (0..500)
            .map(|number| {
                let first = words[number % words.len()];
                let second = words[(number / words.len()) % words.len()];
                let mut application = application(
                    &format!("org.example.{first}{second}{number}.desktop"),
                    &format!("{first} {second} {number}"),
                );
                application.generic_name = format!("{second} application");
                application.comment = format!("Does {first} things with {second} for everyone");
                application.exec = format!("/usr/bin/{}-{number} %U", first.to_lowercase());
                application.indexed(&[format!("{first}-keyword"), format!("{second}-keyword")])
            })
            .collect();
        let mut searcher = Searcher::default();
        searcher.search(&applications, "warm", 8, NOW);
        let texts = ["f", "fir", "firefox", "term 4", "calc", "xyz"];
        let rounds: u32 = 20;
        // the fastest round: a machine busy with other builds slows some rounds, not all
        let fastest = (0..rounds)
            .map(|_round| {
                let started = Instant::now();
                for text in texts {
                    searcher.search(&applications, text, 8, NOW);
                }
                started.elapsed()
            })
            .min()
            .unwrap_or_default();
        let each = fastest / u32::try_from(texts.len()).unwrap();
        eprintln!("search over 500 applications: {each:?} per search");
        assert!(each.as_millis() < 5, "{each:?}");
    }

    #[test]
    fn a_negated_word_excludes_what_it_matches() {
        let applications = [
            application("fox", "Firefox"),
            application("term", "Terminal"),
        ];
        assert_eq!(found(&applications, "!fire", 0), ["term"]);
        assert_eq!(found(&applications, "term !fire", 0), ["term"]);
        assert_eq!(found(&applications, "fire !term", 0), ["fox"]);
    }

    #[test]
    fn frecency_follows_the_launch_count_and_halves_every_two_weeks() {
        let fresh = frecency_of(3, NOW, NOW);
        assert!((fresh - 8.0 * 3.0_f64.ln_1p()).abs() < 1e-9, "{fresh}");
        let aged = frecency_of(3, NOW - 14 * DAY, NOW);
        assert!((aged - 8.0 * 1.5_f64.ln_1p()).abs() < 1e-9, "{aged}");
        assert_eq!(frecency_of(0, NOW, NOW), 0.0);
        assert!(frecency_of(u32::MAX, NOW, NOW) <= 30.0);
    }
}
