//! The benchmark's report and what is read from it: the arithmetic over the runs' readings, the
//! gates of the budgets file, the comparison with a baseline and the report's text. The report is
//! a JSON value, so a gate that asks for a number the report lacks fails.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

/// A JSON number: an integer when the value is one, as the files have always had them.
pub(crate) fn num(value: f64) -> Value {
    if !value.is_finite() {
        Value::Null
    } else if value.fract() == 0.0 && value.abs() < 1e15 {
        Value::from(integral(value))
    } else {
        json!(value)
    }
}

/// An integral value below 1e15, which an i64 holds exactly.
#[expect(clippy::cast_possible_truncation, reason = "integral and below 1e15")]
fn integral(value: f64) -> i64 {
    value as i64
}

/// A count or a size as a float, for the arithmetic of a report; exact far beyond what a run has.
#[expect(
    clippy::cast_precision_loss,
    reason = "a size or a time of a run, far below 2^52"
)]
pub(crate) fn float(value: i64) -> f64 {
    value as f64
}

fn opt(value: Option<f64>) -> Value {
    value.map_or(Value::Null, num)
}

/// Megabytes with one decimal.
pub(crate) fn mb(bytes: f64) -> f64 {
    (bytes / 1_048_576.0 * 10.0).round() / 10.0
}

/// Kilobytes, rounded.
pub(crate) fn kb(bytes: f64) -> f64 {
    (bytes / 1024.0).round()
}

/// The growth from each reading to the next.
pub(crate) fn steps(readings: &[f64]) -> Vec<f64> {
    readings
        .windows(2)
        .filter_map(|pair| match pair {
            [before, after] => Some(after - before),
            _ => None,
        })
        .collect()
}

/// The steps of the reloads: the first reload settles and its step is left out.
pub(crate) fn reload_steps(readings: &[f64]) -> Vec<f64> {
    steps(readings.get(1..).unwrap_or_default())
}

/// The lower median: the element a sorted list has at (len - 1) / 2.
pub(crate) fn lower_median(values: &[f64]) -> Option<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted.get(sorted.len().checked_sub(1)? / 2).copied()
}

/// The growth per reload: the lowest of the last four readings after the settling one against the
/// lowest of the first four, over the reloads between them. A flip lifts a reading, a leak lifts
/// the lowest. `None` below eight readings.
pub(crate) fn reload_growth(readings: &[f64]) -> Option<f64> {
    let readings = readings.get(1..)?;
    let n = readings.len();
    if n < 8 {
        return None;
    }
    let lowest = |slice: &[f64]| slice.iter().copied().fold(f64::INFINITY, f64::min);
    let last = lowest(readings.get(n - 4..)?);
    let first = lowest(readings.get(..4)?);
    Some((last - first) / float(i64::try_from(n - 4).ok()?))
}

/// The median of the samples after the first (the cold one), `None` for none: the element at
/// len / 2 of the sorted list.
pub(crate) fn repeat_median(samples: &[f64]) -> Option<f64> {
    let mut sorted = samples.get(1..)?.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted.get(sorted.len() / 2).copied()
}

/// One of a run's `msg stats` reads, as the growth tracks it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Reading {
    pub(crate) heap: f64,
    pub(crate) rss_anon: f64,
    pub(crate) threads: f64,
    pub(crate) windows: f64,
}

impl Reading {
    pub(crate) fn of(stats: &Value) -> Self {
        let number = |pointer: &str| {
            stats
                .pointer(pointer)
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        };
        Self {
            heap: number("/process/heap/in_use"),
            rss_anon: number("/process/memory/rss_anon"),
            threads: number("/process/threads"),
            windows: stats
                .pointer("/windows")
                .and_then(Value::as_array)
                .map_or(0.0, |windows| {
                    float(i64::try_from(windows.len()).unwrap_or(0))
                }),
        }
    }
}

fn number(value: &Value, pointer: &str) -> Option<f64> {
    value.pointer(pointer).and_then(Value::as_f64)
}

/// The heap the shell owns: the compile with its freed temporaries excluded, and the windows'
/// creation without the first row, which carries the GL setup, which is Mesa's and not ours.
pub(crate) fn owned_heap(stats: &Value) -> Option<f64> {
    let compile = number(stats, "/config/after_trim/heap/in_use")?
        - number(stats, "/config/before_compile/heap/in_use")?;
    let windows: f64 = stats
        .pointer("/windows")?
        .as_array()?
        .iter()
        .skip(1)
        .map(|window| number(window, "/creation_heap").unwrap_or(0.0))
        .sum();
    Some(compile + windows)
}

/// What the shell holds on the GPU, without the freed buffers Mesa keeps for reuse.
fn gpu_held(stats: &Value) -> Option<f64> {
    let gpu = stats.pointer("/process/memory/gpu")?;
    Some(number(gpu, "/total")? - number(gpu, "/purgeable")?)
}

/// The stats of a run's shell: the pss without the driver.
fn pss_own(stats: &Value) -> Option<f64> {
    Some(number(stats, "/process/memory/pss")? - number(stats, "/process/memory/pss_driver")?)
}

fn mb_at(stats: &Value, pointer: &str) -> Value {
    opt(number(stats, pointer).map(mb))
}

/// Everything the report is made of.
pub(crate) struct Inputs {
    pub(crate) renderer: &'static str,
    pub(crate) cores: usize,
    pub(crate) first_frame_ms: Option<u64>,
    pub(crate) compile_ms: Option<u64>,
    pub(crate) settled: Value,
    pub(crate) after: Value,
    pub(crate) idle: Value,
    pub(crate) threads: Vec<String>,
    pub(crate) rounds: Vec<Reading>,
    pub(crate) reloads: Vec<Reading>,
    pub(crate) latency: Value,
    pub(crate) binary_bytes: u64,
    pub(crate) pinentry_bytes: Option<u64>,
    pub(crate) lock_auth_bytes: Option<u64>,
    pub(crate) panel_open: Value,
    pub(crate) panel_closed: Value,
    pub(crate) two: Value,
    pub(crate) two_idle: Value,
    pub(crate) rested: Value,
}

fn column(readings: &[Reading], pick: fn(&Reading) -> f64) -> Vec<f64> {
    readings.iter().map(pick).collect()
}

fn kb_list(values: &[f64]) -> Vec<Value> {
    values.iter().map(|value| num(kb(*value))).collect()
}

fn growth(rounds: &[Reading]) -> Value {
    let heap = steps(&column(rounds, |read| read.heap));
    let rss = steps(&column(rounds, |read| read.rss_anon));
    let threads = rounds
        .last()
        .zip(rounds.first())
        .map(|(last, first)| last.threads - first.threads);
    json!({
        "rounds": rounds.len(),
        "heap_in_use_kb_steps": kb_list(&heap),
        "heap_in_use_kb_per_round": opt(growth_per_round(&column(rounds, |read| read.heap)).map(kb)),
        "rss_anon_kb_steps": kb_list(&rss),
        "rss_anon_kb_per_round": opt(growth_per_round(&column(rounds, |read| read.rss_anon)).map(kb)),
        "threads": opt(threads),
    })
}

/// The growth per round of opens: the lower median of the slopes between every pair of readings
/// after the first round's (a Theil-Sen estimate). The heap flips by a few MB between readings, so
/// a statistic of the steps between neighbours swings with the flips (two steps once read 790 kB
/// under load); the slopes between distant readings average a flip out. A one-off allocation
/// moves few pairs, a leak raises every one. `None` below two readings after the first.
pub(crate) fn growth_per_round(readings: &[f64]) -> Option<f64> {
    let readings = readings.get(1..)?;
    let mut slopes = Vec::new();
    for (at, before) in readings.iter().enumerate() {
        for (apart, later) in readings.iter().skip(at + 1).enumerate() {
            slopes.push((later - before) / float(i64::try_from(apart + 1).ok()?));
        }
    }
    lower_median(&slopes)
}

fn reload_report(reloads: &[Reading]) -> Value {
    let heap = column(reloads, |read| read.heap);
    let rss = column(reloads, |read| read.rss_anon);
    let delta = |pick: fn(&Reading) -> f64| {
        reloads
            .last()
            .zip(reloads.first())
            .map(|(last, first)| pick(last) - pick(first))
    };
    json!({
        "reloads": reloads.len(),
        "heap_in_use_kb_steps": kb_list(&reload_steps(&heap)),
        "heap_in_use_kb_per_reload": opt(reload_growth(&heap).map(kb)),
        "rss_anon_kb_steps": kb_list(&reload_steps(&rss)),
        "rss_anon_kb_per_reload": opt(reload_growth(&rss).map(kb)),
        "threads": opt(delta(|read| read.threads)),
        "windows": opt(delta(|read| read.windows)),
    })
}

fn windows_of(settled: &Value) -> Vec<Value> {
    settled
        .pointer("/windows")
        .and_then(Value::as_array)
        .map(|windows| {
            windows
                .iter()
                .map(|window| {
                    let get = |key: &str| window.get(key).cloned().unwrap_or(Value::Null);
                    json!({
                        "namespace": get("namespace"),
                        "kind": get("kind"),
                        "shown": get("shown"),
                        "starts_hidden": get("starts_hidden"),
                        "creation_heap_kb": opt(number(window, "/creation_heap").map(kb)),
                        "creation_rss_kb": opt(number(window, "/creation_rss").map(kb)),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What a hidden window reads, asks or places is polled or costly: the demands of the windows
/// that are neither shown nor a Logic window.
fn hidden_demand(after: &Value) -> usize {
    after
        .pointer("/windows")
        .and_then(Value::as_array)
        .map_or(0, |windows| {
            windows
                .iter()
                .filter(|window| {
                    let shown = window.get("shown").and_then(Value::as_bool) == Some(true);
                    let logic = window.get("role").and_then(Value::as_str) == Some("logic");
                    !(shown || logic)
                })
                .map(|window| {
                    window
                        .get("demand")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len)
                })
                .sum()
        })
}

fn secs(window: &Value) -> Value {
    json!({
        "seconds": window.get("seconds").cloned().unwrap_or(Value::Null),
        "wakeups": window.get("wakeups").cloned().unwrap_or(Value::Null),
        "cpu_us": window.get("cpu_us").cloned().unwrap_or(Value::Null),
    })
}

/// The report of a bench run.
pub(crate) fn build(inputs: &Inputs) -> Value {
    let Inputs {
        settled,
        after,
        two,
        rested,
        ..
    } = inputs;
    let mut names = inputs.threads.clone();
    names.sort();
    let gpu = match (gpu_held(settled), gpu_held(rested)) {
        (Some(before), Some(later)) => json!({
            "settled_mb": num(mb(before)),
            "rested_mb": num(mb(later)),
            "growth_mb": num(mb(later - before)),
        }),
        _ => Value::Null,
    };
    let bytes_mb = |bytes: u64| num(mb(float(i64::try_from(bytes).unwrap_or(0))));
    json!({
        "version": 1,
        "renderer": inputs.renderer,
        "cores": inputs.cores,
        "startup": {
            "first_frame_ms": inputs.first_frame_ms,
            "config_compile_ms": inputs.compile_ms,
        },
        "settled": {
            "pss_mb": mb_at(settled, "/process/memory/pss"),
            "pss_own_mb": opt(pss_own(settled).map(mb)),
            "pss_anon_mb": mb_at(settled, "/process/memory/pss_anon"),
            "rss_mb": mb_at(settled, "/process/memory/rss"),
            "heap_in_use_mb": mb_at(settled, "/process/heap/in_use"),
            "owned_heap_mb": opt(owned_heap(settled).map(mb)),
            "heap_mapping_mb": mb_at(settled, "/process/memory/heap_mapping"),
            "threads_total": settled.pointer("/process/threads").cloned().unwrap_or(Value::Null),
            "threads_ours": inputs.threads.len(),
            "thread_names": names,
            "windows": windows_of(settled),
            "hidden_demand": hidden_demand(after),
        },
        "idle": inputs.idle,
        "open_panel": secs(&inputs.panel_open),
        "after_panel": secs(&inputs.panel_closed),
        "gpu": gpu,
        "two_outputs": {
            "pss_mb": mb_at(two, "/process/memory/pss"),
            "pss_own_mb": opt(pss_own(two).map(mb)),
            "heap_in_use_mb": mb_at(two, "/process/heap/in_use"),
            "owned_heap_mb": opt(owned_heap(two).map(mb)),
            "windows": two.pointer("/windows").and_then(Value::as_array).map_or(0, Vec::len),
            "idle_wakeups": inputs.two_idle.get("wakeups").cloned().unwrap_or(Value::Null),
            "idle_seconds": inputs.two_idle.get("seconds").cloned().unwrap_or(Value::Null),
        },
        "latency_ms": inputs.latency,
        "growth": growth(&inputs.rounds),
        "reload_growth": reload_report(&inputs.reloads),
        "binary_mb": bytes_mb(inputs.binary_bytes),
        "helpers": {
            "pinentry_mb": inputs.pinentry_bytes.map(bytes_mb),
            "lock_auth_mb": inputs.lock_auth_bytes.map(bytes_mb),
        },
    })
}

/// The latencies of a run: per label, the cold first value and the median of the repeats, in
/// milliseconds. `tip_us` is a tooltip's delay, which is not latency.
pub(crate) fn latency_report(rows: &[(String, i64)], tip_us: i64) -> Value {
    let mut by_label: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for (label, us) in rows {
        let samples = by_label.entry(label).or_default();
        if *us >= 0 {
            let us = if label == "tooltip" { us - tip_us } else { *us };
            samples.push(float(us) / 1000.0);
        }
    }
    let mut report = Map::new();
    for (label, samples) in by_label {
        report.insert(
            label.to_owned(),
            json!({
                "samples_ms": samples.iter().map(|ms| num(*ms)).collect::<Vec<_>>(),
                "first": opt(samples.first().copied()),
                "repeat": opt(repeat_median(&samples)),
            }),
        );
    }
    Value::Object(report)
}

/// A value as the report's text shows it.
pub(crate) fn show(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "null".to_owned(),
        Some(Value::Number(number)) => number.as_f64().map_or_else(
            || number.to_string(),
            |value| match num(value) {
                Value::Number(number) if number.is_i64() => number.to_string(),
                _ => value.to_string(),
            },
        ),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

fn at(report: &Value, pointer: &str) -> String {
    show(report.pointer(pointer))
}

fn joined(report: &Value, pointer: &str) -> String {
    report
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|value| show(Some(value)))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

fn round(value: f64) -> f64 {
    value.round()
}

/// The human-readable lines of a report.
#[expect(clippy::too_many_lines, reason = "a line of the report each")]
pub(crate) fn summary(report: &Value) -> Vec<String> {
    let f = |pointer: &str| number(report, pointer).unwrap_or(f64::NAN);
    let mut lines = vec![
        format!(
            "renderer {}, {} cores",
            at(report, "/renderer"),
            at(report, "/cores")
        ),
        format!(
            "first frame {} ms, config compile {} ms",
            at(report, "/startup/first_frame_ms"),
            at(report, "/startup/config_compile_ms")
        ),
        format!(
            "PSS {} MB, own {} (anon {}), heap in use {} MB (owned {}), threads of ours {}: {}",
            at(report, "/settled/pss_mb"),
            at(report, "/settled/pss_own_mb"),
            at(report, "/settled/pss_anon_mb"),
            at(report, "/settled/heap_in_use_mb"),
            at(report, "/settled/owned_heap_mb"),
            at(report, "/settled/threads_ours"),
            joined(report, "/settled/thread_names")
        ),
        format!(
            "idle {} s: {} wakeups, {} ms CPU",
            at(report, "/idle/seconds"),
            at(report, "/idle/wakeups"),
            round(f("/idle/cpu_us") / 1000.0)
        ),
        format!(
            "panel system tab open {} s: {} wakeups, {} ms CPU; after its hide {} s: {} wakeups",
            at(report, "/open_panel/seconds"),
            at(report, "/open_panel/wakeups"),
            round(f("/open_panel/cpu_us") / 1000.0),
            at(report, "/after_panel/seconds"),
            at(report, "/after_panel/wakeups")
        ),
    ];
    if report.get("gpu").is_some_and(|gpu| !gpu.is_null()) {
        lines.push(format!(
            "GPU {} MB at rest, {} MB once the opened windows hid again",
            at(report, "/gpu/settled_mb"),
            at(report, "/gpu/rested_mb")
        ));
    }
    lines.push(format!(
        "two outputs (scale 2 and 1): PSS {} MB, own {}, heap in use {} MB (owned {}), {} windows, {} idle wakeups in {} s",
        at(report, "/two_outputs/pss_mb"),
        at(report, "/two_outputs/pss_own_mb"),
        at(report, "/two_outputs/heap_in_use_mb"),
        at(report, "/two_outputs/owned_heap_mb"),
        at(report, "/two_outputs/windows"),
        at(report, "/two_outputs/idle_wakeups"),
        at(report, "/two_outputs/idle_seconds")
    ));
    for thread in report
        .pointer("/idle/threads")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        lines.push(format!(
            "  {} {} switches, {} us",
            show(thread.get("name")),
            show(thread.get("switches")),
            show(thread.get("cpu_us"))
        ));
    }
    for (label, latency) in report
        .get("latency_ms")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let samples = latency
            .get("samples_ms")
            .and_then(Value::as_array)
            .map(|samples| {
                samples
                    .iter()
                    .filter_map(Value::as_f64)
                    .map(|ms| num((ms * 10.0).round() / 10.0))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        lines.push(format!(
            "latency {label}: first {} ms, repeat median {} ms, samples {}",
            show(latency.get("first")),
            show(latency.get("repeat")),
            Value::Array(samples)
        ));
    }
    lines.push(format!(
        "growth per round of opens: heap {} kB (steps {}), anonymous RSS {} kB (steps {}), threads {} over {} rounds",
        at(report, "/growth/heap_in_use_kb_per_round"),
        joined(report, "/growth/heap_in_use_kb_steps"),
        at(report, "/growth/rss_anon_kb_per_round"),
        joined(report, "/growth/rss_anon_kb_steps"),
        at(report, "/growth/threads"),
        at(report, "/growth/rounds")
    ));
    lines.push(format!(
        "growth per reload: heap {} kB (steps {}), anonymous RSS {} kB (steps {}), threads {}, windows {} over {} reloads",
        at(report, "/reload_growth/heap_in_use_kb_per_reload"),
        joined(report, "/reload_growth/heap_in_use_kb_steps"),
        at(report, "/reload_growth/rss_anon_kb_per_reload"),
        joined(report, "/reload_growth/rss_anon_kb_steps"),
        at(report, "/reload_growth/threads"),
        at(report, "/reload_growth/windows"),
        at(report, "/reload_growth/reloads")
    ));
    lines.push(format!(
        "binary {} MB, helpers {} and {} MB",
        at(report, "/binary_mb"),
        at(report, "/helpers/pinentry_mb"),
        at(report, "/helpers/lock_auth_mb")
    ));
    lines
}

/// One gate of the budgets file.
#[derive(Debug, PartialEq)]
pub(crate) struct Gate {
    pub(crate) ok: bool,
    pub(crate) line: String,
}

/// Every `LABEL: VALUE <= LIMIT` of the budgets file against the report. The limits are the file's
/// `common` and the report's renderer's; a gate without a limit is skipped, and one whose report
/// lacks the number fails.
#[expect(clippy::too_many_lines, reason = "a row a gate")]
pub(crate) fn gates(report: &Value, budgets: &Value) -> Vec<Gate> {
    let renderer = report.get("renderer").and_then(Value::as_str).unwrap_or("");
    let mut limits = budgets
        .get("common")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(own) = budgets.get(renderer).and_then(Value::as_object) {
        limits.extend(own.clone());
    }
    let value = |pointer: &str| number(report, pointer);
    let per_second = |count: &str, seconds: &str, scale: f64| {
        Some(value(count)? / scale / value(seconds)?).filter(|ratio| ratio.is_finite())
    };
    let rows: Vec<(&str, Option<f64>, Option<f64>)> = {
        let limit = |key: &str| limits.get(key).and_then(Value::as_f64);
        vec![
            (
                "idle wakeups after opening and closing the text windows",
                value("/idle/wakeups"),
                limit("idle_wakeups_max"),
            ),
            (
                "threads of ours",
                value("/settled/threads_ours"),
                limit("threads_ours_max"),
            ),
            (
                "PSS without the GL driver (MB)",
                value("/settled/pss_own_mb"),
                limit("pss_own_mb_max"),
            ),
            (
                "heap in use (MB)",
                value("/settled/heap_in_use_mb"),
                limit("heap_in_use_mb_max"),
            ),
            (
                "heap the shell owns: compile and windows (MB)",
                value("/settled/owned_heap_mb"),
                limit("owned_heap_mb_max"),
            ),
            (
                "heap growth per round of opens (kB)",
                value("/growth/heap_in_use_kb_per_round"),
                limit("growth_heap_kb_per_round_max"),
            ),
            (
                "anonymous RSS growth per round of opens (kB)",
                value("/growth/rss_anon_kb_per_round"),
                limit("growth_rss_anon_kb_per_round_max"),
            ),
            (
                "thread growth over repeated opens",
                value("/growth/threads"),
                Some(0.0),
            ),
            (
                "heap growth per reload (kB)",
                value("/reload_growth/heap_in_use_kb_per_reload"),
                limit("reload_growth_heap_kb_per_reload_max"),
            ),
            (
                "anonymous RSS growth per reload (kB)",
                value("/reload_growth/rss_anon_kb_per_reload"),
                limit("reload_growth_rss_anon_kb_per_reload_max"),
            ),
            (
                "thread growth over reloads",
                value("/reload_growth/threads"),
                Some(0.0),
            ),
            (
                "window growth over reloads",
                value("/reload_growth/windows"),
                Some(0.0),
            ),
            ("binary (MB)", value("/binary_mb"), limit("binary_mb_max")),
            (
                "demand held by hidden windows",
                value("/settled/hidden_demand"),
                limit("hidden_demand_max"),
            ),
            (
                "pinentry-atria (MB)",
                value("/helpers/pinentry_mb"),
                limit("helper_pinentry_mb_max"),
            ),
            (
                "atria-lock-auth (MB)",
                value("/helpers/lock_auth_mb"),
                limit("helper_lock_auth_mb_max"),
            ),
            (
                "wakeups a second with the panel's system tab open",
                per_second("/open_panel/wakeups", "/open_panel/seconds", 1.0),
                limit("open_panel_wakeups_per_s_max"),
            ),
            (
                "CPU ms a second with the panel's system tab open",
                per_second("/open_panel/cpu_us", "/open_panel/seconds", 1000.0),
                limit("open_panel_cpu_ms_per_s_max"),
            ),
            (
                "wakeups after the panel hides",
                value("/after_panel/wakeups"),
                limit("after_panel_wakeups_max"),
            ),
            (
                "GPU memory kept after windows opened and hid (MB)",
                value("/gpu/growth_mb"),
                limit("gpu_growth_after_opens_mb_max"),
            ),
            (
                "idle wakeups on two outputs",
                value("/two_outputs/idle_wakeups"),
                limit("two_outputs_idle_wakeups_max"),
            ),
            (
                "PSS without the GL driver on two outputs (MB)",
                value("/two_outputs/pss_own_mb"),
                limit("two_outputs_pss_own_mb_max"),
            ),
            (
                "heap in use on two outputs (MB)",
                value("/two_outputs/heap_in_use_mb"),
                limit("two_outputs_heap_mb_max"),
            ),
            (
                "heap the shell owns on two outputs (MB)",
                value("/two_outputs/owned_heap_mb"),
                limit("two_outputs_owned_heap_mb_max"),
            ),
        ]
    };
    rows.into_iter()
        .filter_map(|(label, got, limit)| {
            let limit = limit?;
            let ok = got.is_some_and(|got| got <= limit);
            Some(Gate {
                ok,
                line: format!(
                    "{} {label}: {} (limit {})",
                    if ok { "ok  " } else { "FAIL" },
                    got.map_or_else(|| "null".to_owned(), |got| show(Some(&num(got)))),
                    show(Some(&num(limit)))
                ),
            })
        })
        .collect()
}

/// The tracked numbers of a report, in the order the comparison lists them.
fn metrics(report: &Value) -> Vec<(String, Option<f64>)> {
    let value = |pointer: &str| number(report, pointer);
    let seconds = value("/idle/seconds");
    let mut metrics = vec![
        (
            "first_frame_ms".to_owned(),
            value("/startup/first_frame_ms"),
        ),
        (
            "config_compile_ms".to_owned(),
            value("/startup/config_compile_ms"),
        ),
        ("pss_mb".to_owned(), value("/settled/pss_mb")),
        ("pss_own_mb".to_owned(), value("/settled/pss_own_mb")),
        (
            "heap_in_use_mb".to_owned(),
            value("/settled/heap_in_use_mb"),
        ),
        ("owned_heap_mb".to_owned(), value("/settled/owned_heap_mb")),
        (
            "idle_cpu_us_per_s".to_owned(),
            value("/idle/cpu_us")
                .zip(seconds)
                .map(|(cpu, seconds)| cpu / seconds),
        ),
        (
            "idle_switches_per_s".to_owned(),
            value("/idle/wakeups")
                .zip(seconds)
                .map(|(wakeups, seconds)| wakeups / seconds),
        ),
    ];
    let latencies = report.get("latency_ms").and_then(Value::as_object);
    for (suffix, field) in [("first", "first"), ("repeat", "repeat")] {
        for (label, latency) in latencies.into_iter().flatten() {
            metrics.push((
                format!("latency_{label}_{suffix}_ms"),
                latency.get(field).and_then(Value::as_f64),
            ));
        }
    }
    metrics
}

/// The tracked numbers of `report` against the baseline's, reported and never failed: a number
/// above the baseline's × (1 + relative) + floor of its tolerance is `REGRESSED`. Latencies and
/// the startup and idle numbers are timings, the rest sizes.
pub(crate) fn compare_baseline(report: &Value, baseline: &Value) -> Vec<String> {
    let tolerance = |kind: &str, field: &str| {
        baseline
            .pointer(&format!("/tolerance/{kind}/{field}"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    };
    let old: BTreeMap<String, Option<f64>> = metrics(baseline).into_iter().collect();
    metrics(report)
        .into_iter()
        .filter_map(|(key, now)| {
            let now = now?;
            let was = (*old.get(&key)?)?;
            let kind = if ["latency_", "first_frame", "config_compile", "idle_"]
                .iter()
                .any(|prefix| key.starts_with(prefix))
            {
                "timing"
            } else {
                "size"
            };
            let regressed =
                now > was * (1.0 + tolerance(kind, "relative")) + tolerance(kind, "floor");
            Some(format!(
                "{} {key}: {} -> {}",
                if regressed { "REGRESSED" } else { "ok       " },
                show(Some(&num(was))),
                show(Some(&num(now)))
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_integers_when_they_are() {
        assert_eq!(num(25.0).to_string(), "25");
        assert_eq!(num(25.5).to_string(), "25.5");
        assert_eq!(num(f64::NAN), Value::Null);
        assert_eq!(show(Some(&json!(2.0))), "2");
        assert_eq!(show(Some(&json!(0.25))), "0.25");
        assert_eq!(show(None), "null");
    }

    #[test]
    fn sizes_round_to_a_tenth_of_a_megabyte_and_a_kilobyte() {
        assert!((mb(104_857_600.0) - 100.0).abs() < 1e-9);
        assert!((mb(1_572_864.0) - 1.5).abs() < 1e-9);
        assert!((mb(1_048_576.0 * 87.94) - 87.9).abs() < 1e-9);
        assert!((kb(1536.0) - 2.0).abs() < 1e-9);
        assert!((kb(-1536.0) + 2.0).abs() < 1e-9);
    }

    #[test]
    fn steps_are_the_differences_and_the_reloads_skip_the_settling_one() {
        assert_eq!(steps(&[1.0, 4.0, 2.0]), vec![3.0, -2.0]);
        assert_eq!(steps(&[1.0]), Vec::<f64>::new());
        assert_eq!(steps(&[]), Vec::<f64>::new());
        assert_eq!(reload_steps(&[100.0, 1.0, 4.0, 2.0]), vec![3.0, -2.0]);
        assert_eq!(reload_steps(&[100.0]), Vec::<f64>::new());
        assert_eq!(reload_steps(&[]), Vec::<f64>::new());
    }

    #[test]
    fn the_lower_median_is_the_lower_of_the_middle_two() {
        assert_eq!(lower_median(&[]), None);
        assert_eq!(lower_median(&[7.0]), Some(7.0));
        assert_eq!(lower_median(&[1696.0, 790.0]), Some(790.0));
        assert_eq!(lower_median(&[5.0, 1.0, 3.0]), Some(3.0));
        assert_eq!(lower_median(&[4.0, 1.0, 3.0, 2.0]), Some(2.0));
    }

    #[test]
    fn a_leak_raises_the_growth_and_a_one_off_or_a_flip_does_not() {
        // one allocation of 5 MB in one round
        let one_off = [0.0, 100.0, 200.0, 5300.0, 400.0, 500.0, 600.0, 700.0];
        assert_eq!(growth_per_round(&one_off), Some(100.0));
        // every round carries the leak
        let leak = [0.0, 1100.0, 2190.0, 3330.0, 4400.0, 5520.0, 6600.0, 7720.0];
        assert_eq!(growth_per_round(&leak), Some(1102.5));
        // the readings of a loaded run, flipping by MB between rounds: steps of 371 1146 -2830
        // 2655 601 -292 1627, whose lower median alone was 601
        let loaded = [0.0, 371.0, 1517.0, -1313.0, 1342.0, 1943.0, 1651.0, 3278.0];
        assert_eq!(growth_per_round(&loaded), Some(393.0));
        // too few readings
        assert_eq!(growth_per_round(&[0.0, 5.0]), None);
        assert_eq!(growth_per_round(&[0.0, 5.0, 9.0]), Some(4.0));
        assert_eq!(growth_per_round(&[]), None);
    }

    #[test]
    fn the_reload_growth_compares_the_lowest_readings_of_each_end() {
        // the first reading settles; then ten readings of nine reloads' growth
        let mut readings = vec![0.0, 5000.0, 4000.0, 6000.0, 4500.0];
        readings.extend([4200.0, 8000.0, 4300.0, 4400.0, 4100.0]);
        // after the first: [5000 4000 6000 4500 4200 8000 4300 4400 4100], n = 9
        // lowest of the last four 4100, of the first four 4000, over 5
        assert_eq!(reload_growth(&readings), Some(20.0));
        assert_eq!(reload_growth(&readings[..8]), None);
        assert_eq!(reload_growth(&[]), None);
    }

    #[test]
    fn the_repeat_median_leaves_the_cold_sample_out() {
        assert_eq!(repeat_median(&[]), None);
        assert_eq!(repeat_median(&[9.0]), None);
        assert_eq!(repeat_median(&[9.0, 3.0]), Some(3.0));
        assert_eq!(repeat_median(&[9.0, 5.0, 3.0, 4.0]), Some(4.0));
        assert_eq!(repeat_median(&[9.0, 5.0, 3.0, 4.0, 6.0]), Some(5.0));
    }

    #[test]
    fn latencies_are_milliseconds_with_the_tooltip_delay_taken_off() {
        let rows = [
            ("osd".to_owned(), 30_000),
            ("osd".to_owned(), 20_000),
            ("osd".to_owned(), -1),
            ("tooltip".to_owned(), 520_000),
            ("tooltip".to_owned(), -1),
        ];
        let report = latency_report(&rows, 500_000);
        assert_eq!(report["osd"]["samples_ms"], json!([30, 20]));
        assert_eq!(report["osd"]["first"], json!(30));
        assert_eq!(report["osd"]["repeat"], json!(20));
        assert_eq!(report["tooltip"]["samples_ms"], json!([20]));
        assert_eq!(report["tooltip"]["repeat"], Value::Null);
    }

    fn stats(heap: f64, windows: &[(f64, bool)]) -> Value {
        json!({
            "process": { "heap": { "in_use": heap }, "memory": {
                "pss": 100.0 * 1_048_576.0, "pss_driver": 40.0 * 1_048_576.0 } },
            "config": {
                "before_compile": { "heap": { "in_use": 1000.0 } },
                "after_trim": { "heap": { "in_use": 3000.0 } } },
            "windows": windows.iter().map(|(heap, shown)| json!({
                "creation_heap": heap, "shown": shown })).collect::<Vec<_>>(),
        })
    }

    #[test]
    fn the_owned_heap_is_the_compile_and_the_windows_but_the_first() {
        let read = stats(0.0, &[(5000.0, true), (200.0, true), (300.0, false)]);
        assert_eq!(owned_heap(&read), Some(2500.0));
        assert_eq!(pss_own(&read), Some(60.0 * 1_048_576.0));
        assert_eq!(owned_heap(&json!({})), None);
    }

    #[test]
    fn hidden_windows_hold_demand_unless_they_are_logic_windows() {
        let after = json!({ "windows": [
            { "shown": true, "demand": ["a"] },
            { "shown": false, "demand": ["b", "c"] },
            { "shown": false, "role": "logic", "demand": ["d"] },
            { "shown": false },
        ] });
        assert_eq!(hidden_demand(&after), 2);
    }

    fn report() -> Value {
        json!({
            "renderer": "llvmpipe",
            "idle": { "seconds": 50, "wakeups": 0, "cpu_us": 5000 },
            "settled": { "threads_ours": 5, "pss_own_mb": 108.4, "heap_in_use_mb": 87.9,
                "owned_heap_mb": 50.4, "hidden_demand": 0 },
            "growth": { "heap_in_use_kb_per_round": 600, "rss_anon_kb_per_round": 10, "threads": 0 },
            "reload_growth": { "heap_in_use_kb_per_reload": 5, "rss_anon_kb_per_reload": -97,
                "threads": 0, "windows": 0 },
            "open_panel": { "seconds": 10, "wakeups": 453, "cpu_us": 120_000 },
            "after_panel": { "wakeups": 0 },
            "binary_mb": 40.1,
            "helpers": { "pinentry_mb": 1.4, "lock_auth_mb": null },
            "two_outputs": { "idle_wakeups": 0, "pss_own_mb": 113.8, "heap_in_use_mb": 93.3,
                "owned_heap_mb": 56.2 },
            "startup": { "first_frame_ms": 319, "config_compile_ms": 82 },
            "latency_ms": { "osd": { "first": 30.5, "repeat": 20 } },
        })
    }

    fn budgets() -> Value {
        json!({
            "_comment": "text",
            "common": { "idle_wakeups_max": 0, "growth_heap_kb_per_round_max": 512,
                "helper_pinentry_mb_max": 2.0, "helper_lock_auth_mb_max": 1.8,
                "open_panel_wakeups_per_s_max": 300, "open_panel_cpu_ms_per_s_max": 60 },
            "llvmpipe": { "pss_own_mb_max": 135, "binary_mb_max": 64 },
            "gpu": { "pss_own_mb_max": 10, "gpu_growth_after_opens_mb_max": 8 },
        })
    }

    #[test]
    fn a_gate_passes_at_its_limit_and_fails_above_it_or_without_the_number() {
        let found = gates(&report(), &budgets());
        let line = |label: &str| {
            found
                .iter()
                .find(|gate| gate.line.contains(label))
                .map(|gate| (gate.ok, gate.line.clone()))
        };
        assert_eq!(
            line("heap growth per round"),
            Some((
                false,
                "FAIL heap growth per round of opens (kB): 600 (limit 512)".to_owned()
            ))
        );
        assert_eq!(
            line("PSS without the GL driver (MB)"),
            Some((
                true,
                "ok   PSS without the GL driver (MB): 108.4 (limit 135)".to_owned()
            ))
        );
        // a limit with no number in the report
        assert_eq!(
            line("atria-lock-auth"),
            Some((
                false,
                "FAIL atria-lock-auth (MB): null (limit 1.8)".to_owned()
            ))
        );
        // 453 wakeups over 10 s
        assert_eq!(
            line("wakeups a second"),
            Some((
                true,
                "ok   wakeups a second with the panel's system tab open: 45.3 (limit 300)"
                    .to_owned()
            ))
        );
        assert_eq!(
            line("CPU ms a second"),
            Some((
                true,
                "ok   CPU ms a second with the panel's system tab open: 12 (limit 60)".to_owned()
            ))
        );
        // thread and window growth are gated at zero, with no limit in the file
        assert!(line("thread growth over reloads").is_some_and(|(ok, _)| ok));
        // no limit for the renderer's gpu gate: skipped
        assert_eq!(line("GPU memory"), None);
        // the renderer's limits replace the common ones
        let gpu = json!({ "renderer": "gpu", "settled": { "pss_own_mb": 11 } });
        assert!(
            gates(&gpu, &budgets())
                .iter()
                .any(|gate| !gate.ok && gate.line.contains("PSS without the GL driver (MB): 11"))
        );
    }

    #[test]
    fn the_baseline_marks_what_is_above_its_tolerance() {
        let baseline = json!({
            "tolerance": { "timing": { "relative": 1.0, "floor": 10 },
                "size": { "relative": 0.25, "floor": 2 } },
            "startup": { "first_frame_ms": 300, "config_compile_ms": 80 },
            "settled": { "pss_mb": 100, "pss_own_mb": 60, "heap_in_use_mb": 80, "owned_heap_mb": 50 },
            "idle": { "seconds": 50, "wakeups": 0, "cpu_us": 0 },
            "latency_ms": { "osd": { "first": 30, "repeat": 20 } },
        });
        let mut now = baseline.clone();
        // 300 * 2 + 10 = 610 is the limit of a timing; 127 of a size at 100, so 128 regresses
        now["startup"]["first_frame_ms"] = json!(611);
        now["settled"]["pss_mb"] = json!(128);
        now["settled"]["heap_in_use_mb"] = json!(81);
        now["latency_ms"]["osd"]["repeat"] = json!(null);
        let lines = compare_baseline(&now, &baseline);
        assert!(lines.contains(&"REGRESSED first_frame_ms: 300 -> 611".to_owned()));
        assert!(lines.contains(&"REGRESSED pss_mb: 100 -> 128".to_owned()));
        assert!(lines.contains(&"ok        heap_in_use_mb: 80 -> 81".to_owned()));
        assert!(lines.contains(&"ok        latency_osd_first_ms: 30 -> 30".to_owned()));
        // a number the report lacks is not compared
        assert!(
            !lines
                .iter()
                .any(|line| line.contains("latency_osd_repeat_ms"))
        );
        assert_eq!(lines.len(), 9);
    }

    #[test]
    fn the_summary_names_the_numbers_of_the_report() {
        let lines = summary(&report());
        assert_eq!(
            lines.first().map(String::as_str),
            Some("renderer llvmpipe, null cores")
        );
        assert!(lines.iter().any(|line| {
            line.starts_with("growth per round of opens: heap 600 kB (steps ), anonymous RSS 10 kB")
        }));
        assert!(
            lines
                .iter()
                .any(|line| line == "latency osd: first 30.5 ms, repeat median 20 ms, samples []")
        );
        assert!(
            lines
                .iter()
                .any(|line| line == "binary 40.1 MB, helpers 1.4 and null MB")
        );
    }

    #[test]
    fn a_report_is_built_from_the_runs_readings() {
        let settled = stats(90.0 * 1_048_576.0, &[(8_000_000.0, true), (2048.0, true)]);
        let inputs = Inputs {
            renderer: "llvmpipe",
            cores: 4,
            first_frame_ms: Some(300),
            compile_ms: None,
            settled: settled.clone(),
            after: json!({ "windows": [] }),
            idle: json!({ "seconds": 50, "cpu_ticks": 0, "wakeups": 0, "cpu_us": 0, "threads": [] }),
            threads: vec!["services".to_owned(), "atria".to_owned()],
            rounds: [0.0, 1024.0 * 1024.0, 1024.0 * 1024.0 + 2048.0, 2.0e6]
                .map(|heap| Reading {
                    heap,
                    rss_anon: 0.0,
                    threads: 7.0,
                    windows: 0.0,
                })
                .to_vec(),
            reloads: Vec::new(),
            latency: json!({}),
            binary_bytes: 41_943_040,
            pinentry_bytes: None,
            lock_auth_bytes: Some(1_258_291),
            panel_open: json!({ "seconds": 10, "wakeups": 1, "cpu_us": 2, "threads": [] }),
            panel_closed: json!({ "seconds": 10, "wakeups": 0, "cpu_us": 0 }),
            two: settled.clone(),
            two_idle: json!({ "seconds": 50, "wakeups": 0 }),
            rested: settled,
        };
        let report = build(&inputs);
        assert_eq!(
            report["settled"]["thread_names"],
            json!(["atria", "services"])
        );
        assert_eq!(report["settled"]["pss_own_mb"], json!(60));
        assert_eq!(report["settled"]["owned_heap_mb"], json!(0));
        assert_eq!(
            report["settled"]["windows"][1]["creation_heap_kb"],
            json!(2)
        );
        assert_eq!(
            report["growth"]["heap_in_use_kb_steps"],
            json!([1024, 2, 927])
        );
        assert_eq!(report["growth"]["heap_in_use_kb_per_round"], json!(465));
        assert_eq!(report["growth"]["threads"], json!(0));
        assert_eq!(
            report["reload_growth"]["heap_in_use_kb_per_reload"],
            Value::Null
        );
        assert_eq!(report["binary_mb"], json!(40));
        assert_eq!(report["helpers"]["pinentry_mb"], Value::Null);
        assert_eq!(report["helpers"]["lock_auth_mb"], json!(1.2));
        assert_eq!(report["gpu"], Value::Null);
        assert_eq!(report["startup"]["config_compile_ms"], Value::Null);
        assert_eq!(report["two_outputs"]["windows"], json!(2));
        assert_eq!(report["open_panel"]["wakeups"], json!(1));
    }
}
