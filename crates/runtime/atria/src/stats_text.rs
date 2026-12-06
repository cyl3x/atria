//! `atria msg stats` and `atria check --stats` for a person: sections with aligned tables
//! ([`crate::layout`]), the long lists (what windows count, who counts a service) apart from the
//! tables they would widen. And `atria msg status`, one line per service, and `atria msg why`.

use atria_ipc::{
    Cache, Config, Helper, Instances, Mark, Process, Service, Stats, Task, Why, WindowStats,
};

use crate::layout::{Align, Report, micros};

const MB: u64 = 1 << 20;

/// Every section of `stats`; `styled` for a terminal.
pub(crate) fn render(stats: &Stats, styled: bool) -> String {
    let mut report = Report::new(styled);
    process_section(&mut report, &stats.process);
    memory_section(&mut report, &stats.process);
    threads_section(&mut report, &stats.process);
    config_section(&mut report, &stats.config);
    windows_sections(
        &mut report,
        &stats.windows,
        "HEAP, RSS: what creating the window and its GL context added",
    );
    demand_section(&mut report, &stats.windows);
    services_section(&mut report, &stats.services);
    services_demand_section(&mut report, &stats.services);
    costs_section(&mut report, &stats.tasks);
    helpers_section(&mut report, &stats.helpers);
    caches_section(&mut report, &stats.caches);
    report.finish()
}

/// What `check --stats` prints: the config's numbers and the heap each window kind's instance
/// cost on the software renderer.
pub(crate) fn render_check(config: &Config, windows: &[WindowStats], styled: bool) -> String {
    let mut report = Report::new(styled);
    config_section(&mut report, config);
    let note = "HEAP, RSS: what creating one instance adds on the software renderer";
    for (title, note, windows) in groups(windows, note) {
        report.section(title, note);
        let rows: Vec<[String; 5]> = windows
            .iter()
            .map(|window| {
                [
                    window.namespace.clone(),
                    kind(window),
                    match window.instances {
                        Instances::Single => "single",
                        Instances::PerOutput => "per output",
                    }
                    .into(),
                    window.creation_heap.map_or_else(String::new, signed_bytes),
                    window.creation_rss.map_or_else(String::new, signed_bytes),
                ]
            })
            .collect();
        report.table(
            Some(["NAMESPACE", "KIND", "INSTANCES", "HEAP", "RSS"]),
            [
                Align::Left,
                Align::Left,
                Align::Left,
                Align::Right,
                Align::Right,
            ],
            &rows,
        );
    }
    report.finish()
}

/// What `msg status` prints: a line for each service, its state and since when, its failures and
/// what it waits for, what the config and the windows ask of it. Never styled: a script reads it.
pub(crate) fn render_status(services: &[Service]) -> String {
    let rows: Vec<[String; 8]> = services
        .iter()
        .map(|service| {
            [
                service.global.clone(),
                if service.running {
                    state(service)
                } else {
                    "not started".to_owned()
                },
                service
                    .since_ms_ago
                    .map_or_else(String::new, |ms| format!("{} ago", duration(ms))),
                service.restarts.to_string(),
                if service.wanted { "yes" } else { "no" }.to_owned(),
                service.waiting_for.clone(),
                service.demand.join(", "),
                service.last_error.clone(),
            ]
        })
        .collect();
    let mut report = Report::new(false);
    report.table(
        Some([
            "GLOBAL",
            "STATE",
            "SINCE",
            "RESTARTS",
            "WANTED",
            "WAITING FOR",
            "DEMAND",
            "LAST ERROR",
        ]),
        [Align::Left; 8],
        &rows,
    );
    report.finish()
}

/// What `msg why` prints: whether the service runs and why, which window definitions reference
/// the global, what each counting window does with it, and the service's work.
pub(crate) fn render_why(why: &Why, styled: bool) -> String {
    let mut report = Report::new(styled);
    report.section(&why.global, &format!("served by `{}`", why.service));
    let referenced = if why.referenced_by.is_empty() {
        "no loaded window".to_owned()
    } else {
        why.referenced_by.join(", ")
    };
    report.table(
        None,
        [Align::Left, Align::Left],
        &[
            ["state".to_owned(), why.reason.clone()],
            ["referenced by".to_owned(), referenced],
        ],
    );
    report.section(
        "Counting windows",
        "what each shown window and Logic reads, asks and places of it",
    );
    let rows: Vec<[String; 4]> = why
        .windows
        .iter()
        .map(|window| {
            [
                window.window.clone(),
                window.reads.join(", "),
                window.asks.join(", "),
                window.places.join(", "),
            ]
        })
        .collect();
    report.table(
        Some(["WINDOW", "READS", "ASKS", "PLACES"]),
        [Align::Left; 4],
        &rows,
    );
    report.section(
        "Work",
        "the service's items that run, for all of its globals",
    );
    let rows: Vec<[String; 2]> = why
        .work
        .iter()
        .map(|work| [work.item.clone(), work.state.clone()])
        .collect();
    report.table(Some(["ITEM", "STATE"]), [Align::Left; 2], &rows);
    report.finish()
}

/// A service's availability in words. One that connects is `starting`, not unavailable: that is
/// how every service begins, and "unavailable" would read as a failure.
fn state(service: &Service) -> String {
    match service.available {
        Some(true) => "available".to_owned(),
        Some(false)
            if service.unavailable_reason == atria_core::UnavailableReason::Starting.as_str() =>
        {
            atria_core::UnavailableReason::Starting.as_str().to_owned()
        }
        Some(false) => format!("unavailable: {}", service.unavailable_reason),
        None => "-".to_owned(),
    }
}

fn process_section(report: &mut Report, process: &Process) {
    report.section("Process", "");
    report.table(
        None,
        [Align::Left, Align::Left],
        &[
            ["uptime".into(), duration(process.uptime_ms)],
            [
                "CPU".into(),
                format!(
                    "{} on {} threads",
                    duration(process.cpu_ms),
                    process.threads
                ),
            ],
            [
                "switches".into(),
                format!(
                    "{} voluntary, {} forced",
                    process.voluntary_switches, process.involuntary_switches
                ),
            ],
        ],
    );
}

fn memory_section(report: &mut Report, process: &Process) {
    let memory = &process.memory;
    report.section("Memory", "");
    let mut rows = vec![
        [
            "PSS".into(),
            bytes(memory.pss),
            format!("anon {}", bytes(memory.pss_anon)),
            format!("file {}", bytes(memory.pss_file)),
        ],
        [
            "RSS".into(),
            bytes(memory.rss),
            format!("anon {}", bytes(memory.rss_anon)),
            format!("file {}", bytes(memory.rss_file)),
        ],
    ];
    if let Some(gpu) = memory.gpu {
        rows.push([
            "GPU".into(),
            bytes(gpu.total),
            format!("resident {}", bytes(gpu.resident)),
            format!("purgeable {}", bytes(gpu.purgeable)),
        ]);
    }
    rows.push([
        "heap".into(),
        bytes(process.heap.in_use),
        "in use".into(),
        format!("free {}", bytes(process.heap.free)),
    ]);
    rows.push([
        "[heap]".into(),
        bytes(memory.heap_mapping),
        "resident".into(),
        String::new(),
    ]);
    report.table(
        None,
        [Align::Left, Align::Right, Align::Left, Align::Left],
        &rows,
    );
}

fn threads_section(report: &mut Report, process: &Process) {
    if process.thread_cpu.is_empty() {
        return;
    }
    report.section("Threads", "CPU since start, by name, the busiest first");
    let mut threads: Vec<_> = process.thread_cpu.iter().collect();
    threads.sort_by(|a, b| b.cpu_us.cmp(&a.cpu_us).then_with(|| a.name.cmp(&b.name)));
    let rows: Vec<[String; 3]> = threads
        .into_iter()
        .map(|group| {
            [
                group.name.clone(),
                group.threads.to_string(),
                micros(group.cpu_us),
            ]
        })
        .collect();
    report.table(
        Some(["NAME", "THREADS", "CPU"]),
        [Align::Left, Align::Right, Align::Right],
        &rows,
    );
}

fn config_section(report: &mut Report, config: &Config) {
    let size = &config.size;
    report.section(
        "Config",
        &format!(
            "load {}, compiled in {} ms",
            config.loads, config.compile_ms
        ),
    );
    report.line(&format!(
        "{} components, {} items, {} properties, {} bindings, {} repeaters, {} globals",
        size.components, size.items, size.properties, size.bindings, size.repeaters, size.globals,
    ));
    report.line(&format!(
        "the compile added {} to the heap",
        bytes(config.compile_heap)
    ));
    let mark = |label: &str, mark: &Mark| {
        [
            label.to_owned(),
            bytes(mark.heap.in_use),
            bytes(mark.heap.free),
            bytes(mark.rss_anon),
        ]
    };
    report.table(
        Some(["HEAP", "IN USE", "FREE", "ANON RSS"]),
        [Align::Left, Align::Right, Align::Right, Align::Right],
        &[
            mark("before compile", &config.before_compile),
            mark("after compile", &config.after_compile),
            mark("after trim", &config.after_trim),
        ],
    );
}

/// The windows that show from the start and those shown on request, `note` on the first; one
/// section when every window is of one kind.
fn groups<'a>(
    windows: &'a [WindowStats],
    note: &'a str,
) -> Vec<(&'static str, &'a str, Vec<&'a WindowStats>)> {
    let (on_request, from_start): (Vec<_>, Vec<_>) =
        windows.iter().partition(|window| window.starts_hidden);
    if from_start.is_empty() && !on_request.is_empty() {
        return vec![("Windows on request", note, on_request)];
    }
    let mut groups = vec![("Windows", note, from_start)];
    if !on_request.is_empty() {
        groups.push(("Windows on request", "", on_request));
    }
    groups
}

fn windows_sections(report: &mut Report, windows: &[WindowStats], note: &str) {
    for (title, note, windows) in groups(windows, note) {
        report.section(title, note);
        let mut previous: Option<(&str, &str)> = None;
        let rows: Vec<[String; 11]> = windows
            .iter()
            .map(|window| {
                // a per-output window's instances follow each other: its name once
                let this = (window.namespace.as_str(), window.kind.as_str());
                let same = previous == Some(this);
                previous = Some(this);
                let drawn = window.frames.drawn > 0;
                [
                    if same {
                        String::new()
                    } else {
                        window.namespace.clone()
                    },
                    if same { String::new() } else { kind(window) },
                    window.output.clone().unwrap_or_default(),
                    if window.shown { "shown" } else { "hidden" }.into(),
                    size(window),
                    window.creation_heap.map_or_else(String::new, signed_bytes),
                    window.creation_rss.map_or_else(String::new, signed_bytes),
                    window.frames.drawn.to_string(),
                    if drawn {
                        micros(window.frames.mean_us)
                    } else {
                        String::new()
                    },
                    if drawn {
                        micros(window.frames.max_us)
                    } else {
                        String::new()
                    },
                    window.frames.last_minute.to_string(),
                ]
            })
            .collect();
        report.table(
            Some([
                "NAMESPACE",
                "KIND",
                "OUTPUT",
                "STATE",
                "SIZE",
                "HEAP",
                "RSS",
                "FRAMES",
                "MEAN",
                "MAX",
                "LAST MIN",
            ]),
            [
                Align::Left,
                Align::Left,
                Align::Left,
                Align::Left,
                Align::Left,
                Align::Right,
                Align::Right,
                Align::Right,
                Align::Right,
                Align::Right,
                Align::Right,
            ],
            &rows,
        );
    }
}

/// What each window counts, one line for the instances of a window that count the same.
fn demand_section(report: &mut Report, windows: &[WindowStats]) {
    let mut rows: Vec<[String; 2]> = Vec::new();
    let mut previous: Option<(&str, &[String])> = None;
    for window in windows.iter().filter(|window| !window.demand.is_empty()) {
        let label = match &window.output {
            Some(output) => format!("{}@{output}", window.namespace),
            None => window.namespace.clone(),
        };
        let this = (window.namespace.as_str(), window.demand.as_slice());
        match rows.last_mut() {
            Some(last) if previous == Some(this) => {
                last[0].push_str(", ");
                last[0].push_str(&label);
            }
            _ => rows.push([label, window.demand.join(", ")]),
        }
        previous = Some(this);
    }
    if rows.is_empty() {
        return;
    }
    report.section(
        "Demand",
        "what the windows read, ask and place of the services",
    );
    report.table(
        Some(["WINDOW", "DEMAND"]),
        [Align::Left, Align::Left],
        &rows,
    );
}

fn services_section(report: &mut Report, services: &[Service]) {
    report.section(
        "Services",
        "UI APPLY: the UI thread's time applying their updates, in all and the longest",
    );
    let rows: Vec<[String; 6]> = services
        .iter()
        .map(|service| {
            let applied = service.snapshots > 0;
            [
                service.global.clone(),
                state(service),
                service.snapshots.to_string(),
                service
                    .last_snapshot_ms_ago
                    .map_or_else(String::new, |ms| format!("{} ago", duration(ms))),
                if applied {
                    micros(service.apply_us)
                } else {
                    String::new()
                },
                if applied {
                    micros(service.apply_max_us)
                } else {
                    String::new()
                },
            ]
        })
        .collect();
    report.table(
        Some(["GLOBAL", "STATE", "UPDATES", "LAST", "UI APPLY", "MAX"]),
        [
            Align::Left,
            Align::Left,
            Align::Right,
            Align::Right,
            Align::Right,
            Align::Right,
        ],
        &rows,
    );
}

/// What the counting windows ask of each service, and which windows.
fn services_demand_section(report: &mut Report, services: &[Service]) {
    let rows: Vec<[String; 3]> = services
        .iter()
        .filter(|service| !service.demand.is_empty())
        .map(|service| {
            [
                service.global.clone(),
                service.demand.join(", "),
                service.demanded_by.join(", "),
            ]
        })
        .collect();
    if rows.is_empty() {
        return;
    }
    report.section(
        "Service demand",
        "what the counting windows read, ask and place of each service, and which windows",
    );
    report.table(
        Some(["GLOBAL", "DEMAND", "BY"]),
        [Align::Left, Align::Left, Align::Left],
        &rows,
    );
}

fn costs_section(report: &mut Report, tasks: &[Task]) {
    report.section(
        "Service costs",
        "since start; polls: the service's own futures, wall time; jobs: the blocking pool, CPU incl. kernel and wall time",
    );
    let rows: Vec<[String; 10]> = tasks
        .iter()
        .map(|task| {
            [
                task.name.clone(),
                task.polls.to_string(),
                micros(task.poll_us),
                micros(task.poll_max_us),
                task.jobs.to_string(),
                micros(task.job_cpu_us),
                micros(task.job_cpu_max_us),
                micros(task.job_wall_us),
                micros(task.job_wall_max_us),
                task.globals.join(", "),
            ]
        })
        .collect();
    report.table(
        Some([
            "SERVICE",
            "POLLS",
            "POLL TIME",
            "MAX",
            "JOBS",
            "JOB CPU",
            "MAX",
            "JOB WALL",
            "MAX",
            "GLOBALS",
        ]),
        [
            Align::Left,
            Align::Right,
            Align::Right,
            Align::Right,
            Align::Right,
            Align::Right,
            Align::Right,
            Align::Right,
            Align::Right,
            Align::Left,
        ],
        &rows,
    );
}

fn helpers_section(report: &mut Report, helpers: &[Helper]) {
    if helpers.is_empty() {
        return;
    }
    report.section(
        "Helpers",
        "since start; the programs the config runs; LINES: printed by followed ones, one per run that printed",
    );
    let rows: Vec<[String; 6]> = helpers
        .iter()
        .map(|helper| {
            [
                helper.name.clone(),
                helper.kind.as_str().to_owned(),
                helper.runs.to_string(),
                helper.running.to_string(),
                helper.lines.to_string(),
                micros(helper.cpu_us),
            ]
        })
        .collect();
    report.table(
        Some(["HELPER", "KIND", "RUNS", "RUNNING", "LINES", "CPU"]),
        [
            Align::Left,
            Align::Left,
            Align::Right,
            Align::Right,
            Align::Right,
            Align::Right,
        ],
        &rows,
    );
}

fn caches_section(report: &mut Report, caches: &[Cache]) {
    report.section("Caches", "");
    let rows: Vec<[String; 3]> = caches
        .iter()
        .map(|cache| {
            [
                cache.name.clone(),
                cache.entries.to_string(),
                cache.bytes.map_or_else(String::new, bytes),
            ]
        })
        .collect();
    report.table(
        Some(["NAME", "ENTRIES", "DECODED"]),
        [Align::Left, Align::Right, Align::Right],
        &rows,
    );
}

/// The window's kind, and a normal window's title.
fn kind(window: &WindowStats) -> String {
    match &window.title {
        Some(title) => format!("{} {title:?}", window.kind),
        None => window.kind.clone(),
    }
}

fn size(window: &WindowStats) -> String {
    // a window that was never shown has the size of an empty one
    if !window.shown || window.width == 0 && window.height == 0 {
        return String::new();
    }
    let scale = window.scale_milli;
    if scale == 1000 {
        format!("{}x{}", window.width, window.height)
    } else {
        format!(
            "{}x{} @{}.{}",
            window.width,
            window.height,
            scale / 1000,
            (scale % 1000) / 100
        )
    }
}

/// Megabytes (2^20 bytes) with a decimal, kilobytes below one.
fn bytes(value: u64) -> String {
    if value >= MB {
        let tenths = value.saturating_mul(10) / MB;
        format!("{}.{} MB", tenths / 10, tenths % 10)
    } else {
        format!("{} kB", value / 1024)
    }
}

fn signed_bytes(value: i64) -> String {
    let sign = if value < 0 { "-" } else { "+" };
    format!("{sign}{}", bytes(value.unsigned_abs()))
}

fn duration(milliseconds: u64) -> String {
    let seconds = milliseconds / 1000;
    match seconds {
        0 => format!("{milliseconds} ms"),
        1..=59 => format!("{}.{} s", seconds, (milliseconds % 1000) / 100),
        60..=3599 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use atria_ipc::{Frames, Gpu, Heap, Memory, ThreadCpu};

    use super::*;

    /// The first line of `text` that starts with `start` after its indent.
    fn line<'a>(text: &'a str, start: &str) -> &'a str {
        text.lines()
            .find(|line| line.trim_start().starts_with(start))
            .unwrap_or_else(|| panic!("no line {start:?} in\n{text}"))
    }

    fn cells(line: &str) -> Vec<&str> {
        line.split_whitespace().collect()
    }

    fn window(namespace: &str, kind: &str, output: Option<&str>) -> WindowStats {
        WindowStats {
            namespace: namespace.into(),
            kind: kind.into(),
            output: output.map(Into::into),
            instances: if output.is_some() {
                Instances::PerOutput
            } else {
                Instances::Single
            },
            ..WindowStats::default()
        }
    }

    #[test]
    fn a_starting_service_reads_as_starting_and_a_failed_one_as_unavailable() {
        let service = |reason: &str| Service {
            global: "Bluetooth".into(),
            available: Some(false),
            unavailable_reason: reason.into(),
            running: true,
            ..Service::default()
        };
        let stats = |service| Stats {
            services: vec![service],
            ..Stats::default()
        };
        let starting = atria_core::UnavailableReason::Starting.as_str();
        for text in [
            render(&stats(service(starting)), false),
            render_status(&[service(starting)]),
        ] {
            assert!(text.contains("starting"), "{text}");
            assert!(!text.contains("unavailable"), "{text}");
        }
        for text in [
            render(&stats(service("not running")), false),
            render_status(&[service("not running")]),
        ] {
            assert!(text.contains("unavailable: not running"), "{text}");
        }
    }

    #[test]
    fn the_status_has_a_line_for_each_service() {
        let text = render_status(&[
            Service {
                global: "Clock".into(),
                running: true,
                wanted: true,
                ..Service::default()
            },
            Service {
                global: "Bluetooth".into(),
                available: Some(false),
                unavailable_reason: "not running".into(),
                running: true,
                wanted: true,
                since_ms_ago: Some(65_000),
                restarts: 2,
                waiting_for: "its backend to appear".into(),
                last_error: "no owner for org.bluez: timed out".into(),
                ..Service::default()
            },
            Service {
                global: "Pad".into(),
                ..Service::default()
            },
        ]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].trim_start().starts_with("GLOBAL"), "{text}");
        assert!(lines[2].contains("unavailable: not running"), "{text}");
        assert!(lines[2].contains("1m 5s ago"), "{text}");
        assert!(
            lines[2].ends_with("no owner for org.bluez: timed out"),
            "{text}"
        );
        assert!(lines[3].contains("not started"), "{text}");
        assert_eq!(render_status(&[]), "  none");
    }

    #[test]
    fn process_and_memory_read_as_labelled_lines() {
        let stats = Stats {
            process: Process {
                uptime_ms: 134_000,
                threads: 7,
                cpu_ms: 1840,
                voluntary_switches: 4210,
                involuntary_switches: 38,
                memory: Memory {
                    pss: 110 * MB,
                    pss_anon: 90 * MB,
                    pss_file: 20 * MB,
                    heap_mapping: 62 * MB,
                    gpu: Some(Gpu {
                        total: 120 * MB,
                        resident: 100 * MB,
                        purgeable: 2 * MB,
                    }),
                    ..Memory::default()
                },
                heap: Heap {
                    in_use: 31 * MB,
                    free: 24 * MB,
                },
                thread_cpu: vec![
                    ThreadCpu {
                        name: "services".into(),
                        threads: 1,
                        cpu_us: 2_100,
                    },
                    ThreadCpu {
                        name: "atria".into(),
                        threads: 1,
                        cpu_us: 52_000,
                    },
                ],
            },
            ..Stats::default()
        };
        let text = render(&stats, false);
        assert!(text.starts_with("Process\n"), "{text}");
        assert_eq!(cells(line(&text, "uptime")), ["uptime", "2m", "14s"]);
        assert_eq!(
            cells(line(&text, "CPU ")),
            ["CPU", "1.8", "s", "on", "7", "threads"]
        );
        assert_eq!(
            cells(line(&text, "switches")),
            ["switches", "4210", "voluntary,", "38", "forced"]
        );
        assert_eq!(
            cells(line(&text, "PSS")),
            [
                "PSS", "110.0", "MB", "anon", "90.0", "MB", "file", "20.0", "MB"
            ]
        );
        assert_eq!(
            cells(line(&text, "GPU")),
            [
                "GPU",
                "120.0",
                "MB",
                "resident",
                "100.0",
                "MB",
                "purgeable",
                "2.0",
                "MB"
            ]
        );
        assert_eq!(
            cells(line(&text, "heap ")),
            ["heap", "31.0", "MB", "in", "use", "free", "24.0", "MB"]
        );
        assert_eq!(
            cells(line(&text, "[heap]")),
            ["[heap]", "62.0", "MB", "resident"]
        );
        // the busiest thread first
        let atria = text.find("  atria").unwrap_or(usize::MAX);
        let services = text.find("  services").unwrap_or(0);
        assert!(atria < services, "{text}");
        let without_gpu = render(&Stats::default(), false);
        assert!(!without_gpu.contains("GPU"), "{without_gpu}");
    }

    #[test]
    fn the_config_has_its_marks_in_columns() {
        let config = Config {
            loads: 2,
            compile_ms: 203,
            after_trim: Mark {
                heap: Heap {
                    in_use: 31 * MB,
                    free: MB,
                },
                rss_anon: 80 * MB,
            },
            ..Config::default()
        };
        let text = render_check(&config, &[], false);
        assert!(
            text.starts_with("Config   load 2, compiled in 203 ms\n"),
            "{text}"
        );
        assert_eq!(
            cells(line(&text, "after trim")),
            ["after", "trim", "31.0", "MB", "1.0", "MB", "80.0", "MB"]
        );
    }

    #[test]
    fn windows_on_request_are_apart_and_a_per_output_window_names_itself_once() {
        let mut bar_one = window("bar", "Bar", Some("DP-6"));
        bar_one.shown = true;
        bar_one.width = 3440;
        bar_one.height = 30;
        bar_one.scale_milli = 1000;
        bar_one.creation_heap = Some(2_700_000);
        bar_one.frames = Frames {
            drawn: 12,
            mean_us: 900,
            max_us: 2100,
            last_minute: 12,
        };
        bar_one.demand = vec!["Network.traffic".into()];
        let mut bar_two = window("bar", "Bar", Some("eDP-1"));
        bar_two.shown = true;
        bar_two.width = 1600;
        bar_two.height = 30;
        bar_two.scale_milli = 2000;
        bar_two.demand = vec!["Network.traffic".into()];
        let mut osd = window("osd", "Osd", None);
        osd.starts_hidden = true;
        osd.demand = vec!["Power.devices".into()];
        let text = render(
            &Stats {
                windows: vec![bar_one, bar_two, osd],
                ..Stats::default()
            },
            false,
        );
        let first = line(&text, "bar ");
        assert_eq!(
            cells(first),
            [
                "bar", "Bar", "DP-6", "shown", "3440x30", "+2.5", "MB", "12", "900", "us", "2.1",
                "ms", "12"
            ]
        );
        let second = line(&text, "eDP-1");
        assert_eq!(
            cells(second),
            ["eDP-1", "shown", "1600x30", "@2.0", "0", "0"]
        );
        // the second instance's output stands under the first one's
        assert_eq!(first.find("DP-6"), second.find("eDP-1"));
        let windows = text.find("Windows   HEAP, RSS").unwrap_or(usize::MAX);
        let on_request = text.find("Windows on request").unwrap_or(0);
        assert!(windows < on_request, "{text}");
        assert_eq!(
            cells(line(&text, "osd ")),
            ["osd", "Osd", "hidden", "0", "0"]
        );
        // the instances that want the same share a line
        assert_eq!(
            cells(line(&text, "bar@DP-6")),
            ["bar@DP-6,", "bar@eDP-1", "Network.traffic"]
        );
        let demand = text.split_once("\nDemand").map_or("", |(_, demand)| demand);
        assert_eq!(cells(line(demand, "osd")), ["osd", "Power.devices"]);
    }

    #[test]
    fn services_their_demand_costs_and_caches_have_tables_of_their_own() {
        let stats = Stats {
            services: vec![
                Service {
                    global: "Network".into(),
                    available: Some(true),
                    snapshots: 5,
                    last_snapshot_ms_ago: Some(1200),
                    demand: vec!["traffic".into()],
                    demanded_by: vec!["bar@eDP-1".into()],
                    apply_us: 640,
                    apply_max_us: 210,
                    ..Service::default()
                },
                Service {
                    global: "Lists".into(),
                    ..Service::default()
                },
            ],
            tasks: vec![Task {
                name: "network".into(),
                globals: vec!["Network".into()],
                polls: 31,
                poll_us: 4200,
                poll_max_us: 900,
                jobs: 2,
                job_wall_us: 100_000,
                job_wall_max_us: 55_000,
                job_cpu_us: 22_000,
                job_cpu_max_us: 11_000,
                parts: vec![atria_ipc::Part {
                    name: "events".into(),
                    runs: 31,
                }],
            }],
            caches: vec![Cache {
                name: "icons".into(),
                entries: 40,
                bytes: Some(MB),
            }],
            ..Stats::default()
        };
        let text = render(&stats, false);
        assert_eq!(
            cells(line(&text, "Network ")),
            [
                "Network",
                "available",
                "5",
                "1.2",
                "s",
                "ago",
                "640",
                "us",
                "210",
                "us"
            ]
        );
        assert_eq!(cells(line(&text, "Lists")), ["Lists", "-", "0"]);
        assert_eq!(
            cells(line(&text, "Network  traffic")),
            ["Network", "traffic", "bar@eDP-1"]
        );
        assert_eq!(
            cells(line(&text, "network")),
            [
                "network", "31", "4.2", "ms", "900", "us", "2", "22.0", "ms", "11.0", "ms",
                "100.0", "ms", "55.0", "ms", "Network"
            ]
        );
        assert_eq!(cells(line(&text, "icons")), ["icons", "40", "1.0", "MB"]);
        assert!(!text.ends_with('\n'));
        let quiet = render(
            &Stats {
                services: vec![Service {
                    global: "Lists".into(),
                    ..Service::default()
                }],
                ..Stats::default()
            },
            false,
        );
        assert!(!quiet.contains("Service demand"), "{quiet}");
        assert!(!quiet.contains("Demand"), "{quiet}");
    }

    #[test]
    fn helpers_have_a_table_that_a_config_without_helpers_leaves_out() {
        let none = render(&Stats::default(), false);
        assert!(!none.contains("Helpers"), "{none}");
        let stats = Stats {
            helpers: vec![Helper {
                name: "hyprctl clients -j".into(),
                kind: atria_ipc::HelperKind::Source,
                runs: 30,
                running: 1,
                lines: 28,
                cpu_us: 120_000,
            }],
            ..Stats::default()
        };
        let text = render(&stats, false);
        assert!(text.contains("Helpers"), "{text}");
        assert_eq!(
            cells(line(&text, "hyprctl")),
            [
                "hyprctl", "clients", "-j", "source", "30", "1", "28", "120.0", "ms"
            ]
        );
    }

    #[test]
    fn check_lists_each_kind_with_its_instances() {
        let mut bar = window("bar", "Bar", Some("DP-6"));
        bar.creation_heap = Some(-2 * (1 << 20));
        let mut osd = window("osd", "Osd", None);
        osd.starts_hidden = true;
        let text = render_check(&Config::default(), &[bar, osd], false);
        assert_eq!(
            cells(line(&text, "bar")),
            ["bar", "Bar", "per", "output", "-2.0", "MB"]
        );
        assert_eq!(cells(line(&text, "osd")), ["osd", "Osd", "single"]);
        assert!(text.contains("Windows on request"), "{text}");
    }

    #[test]
    fn sizes_and_times_are_short() {
        assert_eq!(bytes(0), "0 kB");
        assert_eq!(bytes(300 * 1024), "300 kB");
        assert_eq!(bytes(MB + MB / 2), "1.5 MB");
        assert_eq!(bytes(110 * MB + MB / 4), "110.2 MB");
        assert_eq!(signed_bytes(-2 * (1 << 20)), "-2.0 MB");
        assert_eq!(signed_bytes(3 << 20), "+3.0 MB");
        assert_eq!(micros(950), "950 us");
        assert_eq!(micros(1900), "1.9 ms");
        assert_eq!(micros(1960), "2.0 ms");
        assert_eq!(micros(2_831_100), "2.8 s");
        assert_eq!(duration(450), "450 ms");
        assert_eq!(duration(5_500), "5.5 s");
        assert_eq!(duration(134_000), "2m 14s");
        assert_eq!(duration(7_380_000), "2h 3m");
    }

    /// Aligns `rows` into columns for `msg status` and `msg list`.
    pub(crate) fn aligned<const N: usize>(rows: &[[String; N]]) -> String {
        if rows.is_empty() {
            return "  none\n".to_owned();
        }
        let width = |column: usize| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or(0)
        };
        let widths: Vec<usize> = (0..N).map(width).collect();
        let mut text = String::new();
        for row in rows {
            let mut line = String::new();
            for (cell, width) in row.iter().zip(&widths) {
                if *width > 0 {
                    let _infallible =
                        std::fmt::Write::write_fmt(&mut line, format_args!("  {cell:<width$}"));
                }
            }
            text.push_str(line.trim_end());
            text.push('\n');
        }
        text
    }

    #[test]
    fn the_status_is_byte_for_byte_the_aligned_table_it_was() {
        let services = [
            Service {
                global: "Clock".into(),
                running: true,
                wanted: true,
                ..Service::default()
            },
            Service {
                global: "Network".into(),
                available: Some(false),
                unavailable_reason: "not running".into(),
                running: true,
                wanted: true,
                since_ms_ago: Some(65_000),
                restarts: 12,
                waiting_for: "its backend to appear".into(),
                demand: vec!["access-points".into(), "traffic".into()],
                last_error: "no owner for org.freedesktop.NetworkManager".into(),
                ..Service::default()
            },
            Service {
                global: "Power".into(),
                ..Service::default()
            },
        ];
        let header = [
            "GLOBAL",
            "STATE",
            "SINCE",
            "RESTARTS",
            "WANTED",
            "WAITING FOR",
            "DEMAND",
            "LAST ERROR",
        ]
        .map(String::from);
        let rows: Vec<[String; 8]> = std::iter::once(header)
            .chain(services.iter().map(|service| {
                [
                    service.global.clone(),
                    if service.running {
                        state(service)
                    } else {
                        "not started".to_owned()
                    },
                    service
                        .since_ms_ago
                        .map_or_else(String::new, |ms| format!("{} ago", duration(ms))),
                    service.restarts.to_string(),
                    if service.wanted { "yes" } else { "no" }.to_owned(),
                    service.waiting_for.clone(),
                    service.demand.join(", "),
                    service.last_error.clone(),
                ]
            }))
            .collect();
        let mut expected = aligned(&rows);
        expected.truncate(expected.trim_end().len());
        assert_eq!(render_status(&services), expected);
    }

    #[test]
    fn why_says_how_the_service_runs_who_references_it_and_what_it_works_on() {
        let why = Why {
            global: "Network".into(),
            service: "network".into(),
            running: true,
            reason: "runs: a loaded window references it".into(),
            referenced_by: vec!["Bar".into(), "Panel".into()],
            windows: vec![
                atria_ipc::WhyWindow {
                    window: "bar@eDP-1".into(),
                    reads: vec!["access-points".into()],
                    asks: vec!["traffic(\"wlan0\")".into()],
                    places: vec![],
                },
                atria_ipc::WhyWindow {
                    window: "agents".into(),
                    places: vec!["NetworkSecretAgent".into()],
                    ..atria_ipc::WhyWindow::default()
                },
            ],
            work: vec![atria_ipc::WorkItem {
                item: "scan".into(),
                state: "running".into(),
            }],
        };
        assert_eq!(
            render_why(&why, false),
            "\
Network   served by `network`
  state          runs: a loaded window references it
  referenced by  Bar, Panel

Counting windows   what each shown window and Logic reads, asks and places of it
  WINDOW     READS          ASKS              PLACES
  bar@eDP-1  access-points  traffic(\"wlan0\")
  agents                                      NetworkSecretAgent

Work   the service's items that run, for all of its globals
  ITEM  STATE
  scan  running"
        );
        let idle = Why {
            global: "Clock".into(),
            service: "clock".into(),
            reason: "doesn't run: no loaded window references it".into(),
            ..Why::default()
        };
        let text = render_why(&idle, false);
        assert!(text.contains("referenced by  no loaded window"), "{text}");
        assert!(
            text.contains("reads, asks and places of it\n  none\n"),
            "{text}"
        );
    }
}
