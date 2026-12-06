//! The `allow-unused` rule: it needs what the other rules' findings used, so `run` collects it
//! after them and this rule's own `run` is empty.

use std::ops::Range;

use atria_core::Place;

use super::view::{At, Config};
use super::{Group, RULES, Renderers, Rule, Sink, Used, allow_comment};

pub(crate) const ALLOW_UNUSED: Rule = Rule {
    name: "allow-unused",
    group: Group::Bindings,
    summary: "An `allow` comment names no rule, or silences nothing.",
    renderers: Renderers::Both,
    run: |_, _| {},
};

/// The allow comments of the config's files that name no rule, or a rule that ran over their
/// code and found nothing there to silence. Comments in code no window reaches are skipped.
pub(super) fn unused(config: &Config<'_>, used: &Used, gpu: bool, out: &mut Sink<'_>) {
    for (file, source) in config
        .files
        .iter()
        .enumerate()
        .filter(|(_, file)| file.config)
    {
        let reached: Vec<Range<usize>> = config
            .components
            .iter()
            .filter(|component| !component.library)
            .filter_map(|component| component.extent)
            .filter(|extent| extent.file == file)
            .map(|extent| extent.place.start..extent.place.end)
            .collect();
        let mut line_start = 0;
        for (index, line) in source.text.split_inclusive('\n').enumerate() {
            let (number, start) = (index + 1, line_start);
            line_start += line.len();
            let Some(comment) = allow_comment(line) else {
                continue;
            };
            if !reached
                .iter()
                .any(|range| range.contains(&(start + comment.names_at)))
            {
                continue;
            }
            let place = |from: usize, to: usize| {
                Some(At {
                    file,
                    place: place_in_line(line, number, start, from, to)?,
                })
            };
            let mut name_at = comment.names_at;
            for part in comment.names.split(',') {
                let name = part.trim();
                let from = name_at + part.len() - part.trim_start().len();
                name_at += part.len() + 1;
                if name.is_empty() {
                    continue;
                }
                let Some(rule) = RULES.iter().find(|rule| rule.name == name) else {
                    let at = place(from, from + name.len());
                    out.warning(at, format!("`{name}` names no rule"))
                        .label(at, "unknown rule")
                        .help("remove it, or spell a rule from the lints page of `atria docs`");
                    continue;
                };
                let ran = rule.renderers.runs(gpu);
                if ran
                    && rule.name != ALLOW_UNUSED.name
                    && !used.contains(&(file, number, rule.name))
                {
                    out.warning(
                        place(
                            comment.names_at - "allow(".len(),
                            comment.names_at + comment.names.len() + 1,
                        ),
                        format!("the allow of `{name}` silences nothing"),
                    )
                    .help("remove it");
                }
            }
        }
    }
}

/// The bytes `from..to` of `line`, which is line `number` and starts at byte `start` of its file.
fn place_in_line(line: &str, number: usize, start: usize, from: usize, to: usize) -> Option<Place> {
    let column = |offset: usize| Some(line.get(..offset)?.chars().count() + 1);
    Some(Place {
        start: start + from,
        end: start + to,
        line: number,
        column: column(from)?,
        end_line: number,
        end_column: column(to)?,
    })
}
