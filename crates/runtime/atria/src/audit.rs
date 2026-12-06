//! What changed between two `stats` answers: the per-service rates `atria msg stats --watch`
//! shows under the totals, and the audit of `atria msg stats --sample` that holds them against
//! budgets. Plain functions over [`Stats`], so the CLI and the tests read them the same way.

use atria_ipc::{Helper, Stats, Task};

use crate::layout::{Align, Report, micros, micros_f};

/// A recurring blocking job (at least [`RECURRING`] in the sample) whose mean wall or CPU time
/// is above this is a suspect: a periodic read of that cost is what an idle shell must not have.
const JOB_BUDGET_US: u64 = 5_000;
/// How many jobs in a sample make a job recurring: one is a user's action or a startup read.
const RECURRING: u64 = 2;
/// Wakeups of one service per second (polls and blocking jobs) above which an idle shell is
/// suspect; the idle budget is 0 for the shell as a whole.
const WAKEUPS_PER_SECOND: f64 = 2.0;
/// CPU of one service, per minute, that nothing shown explains: its polls, blocking jobs and the
/// UI thread's work applying its updates.
const UNEXPLAINED_CPU_US_PER_MINUTE: f64 = 30_000.0;

/// The names of the threads that run services: the runtime's and its blocking pool's.
const SERVICES_THREADS: &str = "services";

/// How many threads the threads line names, the busiest first.
const TOP_THREADS: usize = 5;

/// How many parts a wakeups suspect names, the most often first.
const TOP_PARTS: usize = 3;

/// The unit rates are shown in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Per {
    Second,
    Minute,
}

impl Per {
    fn seconds(self) -> f64 {
        match self {
            Self::Second => 1.0,
            Self::Minute => 60.0,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Second => "second",
            Self::Minute => "minute",
        }
    }
}

/// One service's changes between two answers.
#[derive(Debug)]
struct TaskRate {
    name: String,
    /// The windows that count something of the globals, now.
    demanded_by: Vec<String>,
    polls: u64,
    poll_us: u64,
    jobs: u64,
    job_wall_us: u64,
    job_cpu_us: u64,
    /// Since start, not in the sample: a maximum has no rate.
    job_wall_max_us: u64,
    /// How often its parts ran in the sample, the most often first; none that didn't.
    parts: Vec<(String, u64)>,
    /// The UI thread's time applying the globals' updates.
    apply_us: u64,
}

impl TaskRate {
    /// Its polls' and the UI thread's apply's wall time and its jobs' CPU: an upper bound of its
    /// CPU, as preemption inside a poll counts.
    fn busy_us(&self) -> u64 {
        self.poll_us
            .saturating_add(self.job_cpu_us)
            .saturating_add(self.apply_us)
    }

    fn wakeups(&self) -> u64 {
        self.polls.saturating_add(self.jobs)
    }

    /// The parts that ran most, with their rates: `toplevels 9.5/s, events 9.6/s`.
    fn busiest_parts(&self, seconds: f64) -> String {
        let rate = |runs: u64| {
            if seconds > 0.0 {
                float(runs) / seconds
            } else {
                0.0
            }
        };
        self.parts
            .iter()
            .take(TOP_PARTS)
            .map(|(name, runs)| format!("{name} {:.1}/s", rate(*runs)))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// One program's changes between two answers.
#[derive(Debug)]
struct HelperRate {
    name: String,
    kind: &'static str,
    runs: u64,
    lines: u64,
    cpu_us: u64,
}

/// What changed in `seconds` between `before` and `after`.
#[derive(Debug)]
pub(crate) struct Rates {
    seconds: f64,
    process_cpu_us: u64,
    threads: Vec<(String, u64)>,
    tasks: Vec<TaskRate>,
    helpers: Vec<HelperRate>,
}

impl Rates {
    /// The differences of the counters. The interval is the shell's own uptime between the two
    /// answers.
    pub(crate) fn between(before: &Stats, after: &Stats) -> Self {
        let millis = after
            .process
            .uptime_ms
            .saturating_sub(before.process.uptime_ms);
        let tasks = after
            .tasks
            .iter()
            .map(|task| {
                let earlier = before
                    .tasks
                    .iter()
                    .find(|earlier| earlier.name == task.name)
                    .cloned()
                    .unwrap_or_default();
                task_rate(task, &earlier, before, after)
            })
            .collect();
        let helpers = after
            .helpers
            .iter()
            .map(|helper| helper_rate(helper, &before.helpers))
            .collect();
        let mut threads: Vec<(String, u64)> = after
            .process
            .thread_cpu
            .iter()
            .map(|group| {
                let earlier = before
                    .process
                    .thread_cpu
                    .iter()
                    .find(|earlier| earlier.name == group.name)
                    .map_or(0, |earlier| earlier.cpu_us);
                (group.name.clone(), group.cpu_us.saturating_sub(earlier))
            })
            .collect();
        threads.sort_by_key(|(_, cpu_us)| std::cmp::Reverse(*cpu_us));
        Self {
            seconds: float(millis) / 1000.0,
            process_cpu_us: after
                .process
                .cpu_ms
                .saturating_sub(before.process.cpu_ms)
                .saturating_mul(1000),
            threads,
            tasks,
            helpers,
        }
    }

    fn rate(&self, amount: u64, per: Per) -> f64 {
        if self.seconds <= 0.0 {
            return 0.0;
        }
        float(amount) / self.seconds * per.seconds()
    }

    fn attributed_us(&self) -> u64 {
        self.tasks
            .iter()
            .fold(0, |sum, task| sum.saturating_add(task.busy_us()))
    }

    /// The rates per `per`: the process's CPU with what the services account for and the
    /// busiest threads, then the services that did something; `styled` for a terminal.
    pub(crate) fn render(&self, per: Per, styled: bool) -> String {
        let mut report = Report::new(styled);
        self.write(&mut report, per);
        report.finish()
    }

    fn write(&self, report: &mut Report, per: Per) {
        report.section(
            "Rates",
            &format!("per {} over {:.1} s", per.word(), self.seconds),
        );
        let attributed = self.attributed_us();
        let threads: Vec<String> = self
            .threads
            .iter()
            .filter(|(_, cpu_us)| *cpu_us > 0)
            .take(TOP_THREADS)
            .map(|(name, cpu_us)| format!("{name} {}", self.time(*cpu_us, per)))
            .collect();
        let mut rows = vec![
            [
                "CPU".to_owned(),
                self.time(self.process_cpu_us, per),
                String::new(),
            ],
            [
                "services".to_owned(),
                self.time(attributed, per),
                "their polls, blocking jobs and the UI thread's work on their updates".to_owned(),
            ],
            [
                "unattributed".to_owned(),
                self.time(self.process_cpu_us.saturating_sub(attributed), per),
                "mostly drawing, on the UI thread and the renderer's".to_owned(),
            ],
        ];
        if !threads.is_empty() {
            rows.push(["threads".to_owned(), String::new(), threads.join(", ")]);
        }
        report.table(None, [Align::Left, Align::Right, Align::Left], &rows);
        report.section(
            "Service rates",
            &format!(
                "per {}; JOB WALL: the mean in the sample, MAX since start",
                per.word()
            ),
        );
        let rows: Vec<[String; 8]> = self
            .tasks
            .iter()
            .filter(|task| task.wakeups() > 0 || task.apply_us > 0)
            .map(|task| {
                let mean = task.job_wall_us.checked_div(task.jobs);
                [
                    task.name.clone(),
                    format!("{:.1}", self.rate(task.wakeups(), per)),
                    self.time(task.poll_us, per),
                    format!("{:.1}", self.rate(task.jobs, per)),
                    self.time(task.job_cpu_us, per),
                    mean.map_or_else(String::new, micros),
                    mean.map_or_else(String::new, |_| micros(task.job_wall_max_us)),
                    self.time(task.apply_us, per),
                ]
            })
            .collect();
        report.table(
            Some([
                "SERVICE",
                "WAKEUPS",
                "POLL TIME",
                "JOBS",
                "JOB CPU",
                "JOB WALL",
                "MAX",
                "UI APPLY",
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
            ],
            &rows,
        );
        self.write_helpers(report, per);
    }

    fn write_helpers(&self, report: &mut Report, per: Per) {
        let rows: Vec<[String; 5]> = self
            .helpers
            .iter()
            .filter(|helper| helper.runs > 0 || helper.lines > 0 || helper.cpu_us > 0)
            .map(|helper| {
                [
                    helper.name.clone(),
                    helper.kind.to_owned(),
                    format!("{:.1}", self.rate(helper.runs, per)),
                    format!("{:.1}", self.rate(helper.lines, per)),
                    self.time(helper.cpu_us, per),
                ]
            })
            .collect();
        if rows.is_empty() {
            return;
        }
        report.section(
            "Helper rates",
            &format!("per {}; the programs the config runs", per.word()),
        );
        report.table(
            Some(["HELPER", "KIND", "RUNS", "LINES", "CPU"]),
            [
                Align::Left,
                Align::Left,
                Align::Right,
                Align::Right,
                Align::Right,
            ],
            &rows,
        );
    }

    fn time(&self, microseconds: u64, per: Per) -> String {
        micros_f(self.rate(microseconds, per))
    }

    /// What is out of budget: one line each. Empty when nothing is.
    pub(crate) fn suspects(&self) -> Vec<String> {
        let mut suspects = Vec::new();
        for task in &self.tasks {
            let mean = |total: u64| total.checked_div(task.jobs).unwrap_or(0);
            if task.jobs >= RECURRING
                && (mean(task.job_wall_us) > JOB_BUDGET_US || mean(task.job_cpu_us) > JOB_BUDGET_US)
            {
                suspects.push(format!(
                    "{}: {} blocking jobs in {:.0} s, each {} wall and {} CPU on average (longest since start {}): \
                     a recurring job above {}, {} of CPU per minute",
                    task.name,
                    task.jobs,
                    self.seconds,
                    micros(mean(task.job_wall_us)),
                    micros(mean(task.job_cpu_us)),
                    micros(task.job_wall_max_us),
                    micros(JOB_BUDGET_US),
                    self.time(task.job_cpu_us, Per::Minute),
                ));
            }
            let wakeups = self.rate(task.wakeups(), Per::Second);
            if wakeups > WAKEUPS_PER_SECOND {
                let parts = task.busiest_parts(self.seconds);
                suspects.push(format!(
                    "{}: {wakeups:.1} wakeups per second (polls and blocking jobs), over the idle budget of {WAKEUPS_PER_SECOND}{}",
                    task.name,
                    if parts.is_empty() { String::new() } else { format!("; most often: {parts}") },
                ));
            }
            let cpu = self.rate(task.busy_us(), Per::Minute);
            if cpu > UNEXPLAINED_CPU_US_PER_MINUTE && task.demanded_by.is_empty() {
                suspects.push(format!(
                    "{}: {} of CPU per minute while no counting window uses it",
                    task.name,
                    micros_f(cpu)
                ));
            }
        }
        let on_services = self
            .threads
            .iter()
            .filter(|(name, _)| name.starts_with(SERVICES_THREADS))
            .fold(0_u64, |sum, (_, cpu_us)| sum.saturating_add(*cpu_us));
        let counted = self.tasks.iter().fold(0_u64, |sum, task| {
            sum.saturating_add(task.poll_us)
                .saturating_add(task.job_cpu_us)
        });
        let per_minute = self.rate(on_services.saturating_sub(counted), Per::Minute);
        if per_minute > UNEXPLAINED_CPU_US_PER_MINUTE {
            suspects.push(format!(
                "{} of CPU per minute on the services threads belongs to no service's polls or \
                 blocking jobs: a task a service spawned itself, or a library's thread",
                micros_f(per_minute)
            ));
        }
        suspects
    }

    /// The audit: the rates per minute, then the suspects against the budgets; `styled` for a
    /// terminal.
    pub(crate) fn audit(&self, styled: bool) -> String {
        let mut report = Report::new(styled);
        self.write(&mut report, Per::Minute);
        report.section(
            "Suspects",
            &format!(
                "budgets: a recurring blocking job at most {}, at most {WAKEUPS_PER_SECOND} \
                 wakeups a second per service, {} of CPU a minute for a service no window uses",
                micros(JOB_BUDGET_US),
                micros_f(UNEXPLAINED_CPU_US_PER_MINUTE)
            ),
        );
        let suspects = self.suspects();
        if suspects.is_empty() {
            report.line("none");
        }
        for suspect in &suspects {
            report.line(suspect);
        }
        report.finish()
    }
}

fn task_rate(task: &Task, earlier: &Task, before: &Stats, after: &Stats) -> TaskRate {
    let applied = |stats: &Stats| {
        stats
            .services
            .iter()
            .filter(|service| task.globals.contains(&service.global))
            .fold(0_u64, |sum, service| sum.saturating_add(service.apply_us))
    };
    let mut demanded_by: Vec<String> = after
        .services
        .iter()
        .filter(|service| task.globals.contains(&service.global))
        .flat_map(|service| service.demanded_by.iter().cloned())
        .collect();
    demanded_by.sort();
    demanded_by.dedup();
    TaskRate {
        name: task.name.clone(),
        demanded_by,
        polls: task.polls.saturating_sub(earlier.polls),
        poll_us: task.poll_us.saturating_sub(earlier.poll_us),
        jobs: task.jobs.saturating_sub(earlier.jobs),
        job_wall_us: task.job_wall_us.saturating_sub(earlier.job_wall_us),
        job_cpu_us: task.job_cpu_us.saturating_sub(earlier.job_cpu_us),
        job_wall_max_us: task.job_wall_max_us,
        parts: parts_run(task, earlier),
        apply_us: applied(after).saturating_sub(applied(before)),
    }
}

fn helper_rate(helper: &Helper, earlier: &[Helper]) -> HelperRate {
    let before = earlier
        .iter()
        .find(|before| before.name == helper.name && before.kind == helper.kind)
        .cloned()
        .unwrap_or_default();
    HelperRate {
        name: helper.name.clone(),
        kind: helper.kind.as_str(),
        runs: helper.runs.saturating_sub(before.runs),
        lines: helper.lines.saturating_sub(before.lines),
        cpu_us: helper.cpu_us.saturating_sub(before.cpu_us),
    }
}

/// The parts that ran since `earlier`, the most often first.
fn parts_run(task: &Task, earlier: &Task) -> Vec<(String, u64)> {
    let mut parts: Vec<(String, u64)> = task
        .parts
        .iter()
        .map(|part| {
            let before = earlier
                .parts
                .iter()
                .find(|before| before.name == part.name)
                .map_or(0, |before| before.runs);
            (part.name.clone(), part.runs.saturating_sub(before))
        })
        .filter(|(_, runs)| *runs > 0)
        .collect();
    parts.sort_by_key(|(_, runs)| std::cmp::Reverse(*runs));
    parts
}

#[expect(
    clippy::cast_precision_loss,
    reason = "microseconds and counts of a sample, far below 2^53"
)]
fn float(value: u64) -> f64 {
    value as f64
}

#[cfg(test)]
mod tests {
    use atria_ipc::{Process, Service, ThreadCpu};

    use super::*;

    fn stats(uptime_ms: u64, cpu_ms: u64, system: Task, apply_us: u64) -> Stats {
        Stats {
            process: Process {
                uptime_ms,
                cpu_ms,
                thread_cpu: vec![ThreadCpu {
                    name: "services-blocking".into(),
                    threads: 1,
                    cpu_us: system.job_cpu_us,
                }],
                ..Process::default()
            },
            services: vec![Service {
                global: "System".into(),
                apply_us,
                ..Service::default()
            }],
            tasks: vec![Task {
                globals: vec!["System".into()],
                ..system
            }],
            ..Stats::default()
        }
    }

    fn system(polls: u64, jobs: u64, wall_us: u64, cpu_us: u64) -> Task {
        Task {
            name: "system".into(),
            polls,
            poll_us: polls * 100,
            jobs,
            job_wall_us: wall_us,
            job_wall_max_us: wall_us.checked_div(jobs).unwrap_or(0),
            job_cpu_us: cpu_us,
            ..Task::default()
        }
    }

    /// The incident: a sensor read of 50 ms wall and 11 ms CPU at every 3 s tick.
    #[test]
    fn a_recurring_slow_job_is_a_suspect() {
        let before = stats(10_000, 100, system(10, 4, 200_000, 44_000), 0);
        let after = stats(70_000, 410, system(70, 24, 1_200_000, 264_000), 3_000);
        let rates = Rates::between(&before, &after);
        let suspects = rates.suspects();
        assert!(
            suspects
                .iter()
                .any(|line| line.starts_with("system: 20 blocking jobs in 60 s, each 50.0 ms wall")),
            "{suspects:?}"
        );
        assert!(
            suspects
                .iter()
                .any(|line| line.contains("(longest since start ")),
            "{suspects:?}"
        );
        let text = rates.audit(false);
        assert!(text.contains("POLL TIME"), "{text}");
        assert!(
            text.lines()
                .any(|line| line.split_whitespace().eq(["CPU", "310.0", "ms"])),
            "{text}"
        );
        assert!(text.contains("\n  system "), "{text}");
        let suspects = text.find("\nSuspects   budgets:").unwrap_or(usize::MAX);
        let suspect = text.find("\n  system: 20 blocking jobs").unwrap_or(0);
        assert!(suspects < suspect, "{text}");
    }

    #[test]
    fn a_quiet_shell_has_no_suspects() {
        let before = stats(10_000, 100, system(10, 1, 400, 300), 0);
        let after = stats(70_000, 110, system(11, 1, 400, 300), 20);
        let rates = Rates::between(&before, &after);
        assert_eq!(rates.suspects(), Vec::<String>::new());
        assert!(rates.audit(false).ends_with("uses\n  none"));
    }

    #[test]
    fn helpers_are_rates_of_what_they_did_in_the_sample() {
        let helper = |runs, lines, cpu_us| Helper {
            name: "ls".into(),
            runs,
            lines,
            cpu_us,
            ..Helper::default()
        };
        let mut before = stats(0, 0, system(0, 0, 0, 0), 0);
        before.helpers = vec![helper(10, 10, 1_000)];
        let mut after = stats(10_000, 0, system(0, 0, 0, 0), 0);
        after.helpers = vec![helper(15, 40, 11_000), Helper::default()];
        let rates = Rates::between(&before, &after);
        let text = rates.render(Per::Second, false);
        assert!(text.contains("Helper rates"), "{text}");
        let row = text
            .lines()
            .find(|line| line.trim_start().starts_with("ls "))
            .unwrap();
        assert_eq!(
            row.split_whitespace().collect::<Vec<_>>(),
            ["ls", "source", "0.5", "3.0", "1.0", "ms"]
        );
        after.helpers = vec![helper(10, 10, 1_000)];
        let quiet = Rates::between(&before, &after).render(Per::Second, false);
        assert!(!quiet.contains("Helper rates"), "{quiet}");
    }

    #[test]
    fn a_single_slow_job_is_not_recurring() {
        let before = stats(0, 0, system(0, 0, 0, 0), 0);
        let after = stats(60_000, 5, system(2, 1, 80_000, 12_000), 0);
        assert_eq!(Rates::between(&before, &after).suspects().len(), 0);
    }

    #[test]
    fn many_wakeups_are_a_suspect() {
        let before = stats(0, 0, system(0, 0, 0, 0), 0);
        let after = stats(10_000, 20, system(60, 0, 0, 0), 0);
        let suspects = Rates::between(&before, &after).suspects();
        assert!(
            suspects[0].contains("6.0 wakeups per second"),
            "{suspects:?}"
        );
    }

    #[test]
    fn the_wakeups_suspect_names_the_parts_that_ran_most() {
        let part = |name: &str, runs| atria_ipc::Part {
            name: name.into(),
            runs,
        };
        let before = stats(0, 0, system(0, 0, 0, 0), 0);
        let mut after = stats(10_000, 20, system(60, 0, 0, 0), 0);
        after.tasks[0].parts = vec![
            part("start", 1),
            part("events", 60),
            part("toplevels", 95),
            part("idle", 3),
            part("clipboard", 2),
        ];
        let suspects = Rates::between(&before, &after).suspects();
        assert!(
            suspects[0].ends_with("of 2; most often: toplevels 9.5/s, events 6.0/s, idle 0.3/s"),
            "{suspects:?}"
        );
    }

    #[test]
    fn cpu_no_window_uses_is_a_suspect_and_cpu_a_window_uses_is_not() {
        let before = stats(0, 0, system(0, 0, 0, 0), 0);
        let mut after = stats(60_000, 200, system(5, 0, 0, 0), 120_000);
        let suspects = Rates::between(&before, &after).suspects();
        assert!(
            suspects
                .iter()
                .any(|line| line.contains("while no counting window uses it")),
            "{suspects:?}"
        );
        after.services[0].demanded_by = vec!["bar@eDP-1".into()];
        let suspects = Rates::between(&before, &after).suspects();
        assert!(
            !suspects
                .iter()
                .any(|line| line.contains("while no counting window uses it")),
            "{suspects:?}"
        );
    }

    #[test]
    fn services_thread_time_nobody_counted_is_a_suspect() {
        let mut before = stats(0, 0, system(0, 0, 0, 0), 0);
        let mut after = stats(60_000, 400, system(5, 0, 0, 0), 0);
        let on = |stats: &mut Stats, cpu_us| {
            stats.process.thread_cpu = vec![ThreadCpu {
                name: "services".into(),
                threads: 1,
                cpu_us,
            }];
        };
        on(&mut before, 0);
        on(&mut after, 300_000);
        let suspects = Rates::between(&before, &after).suspects();
        assert!(
            suspects
                .iter()
                .any(|line| line.contains("belongs to no service")),
            "{suspects:?}"
        );
        on(&mut after, 300);
        assert_eq!(
            Rates::between(&before, &after).suspects(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_counter_that_went_down_is_no_negative_rate() {
        let before = stats(0, 50, system(100, 10, 1000, 1000), 500);
        let after = stats(1_000, 10, system(5, 1, 100, 100), 0);
        let rates = Rates::between(&before, &after);
        assert_eq!(rates.process_cpu_us, 0);
        assert_eq!(rates.tasks[0].polls, 0);
        assert!(
            rates
                .render(Per::Second, false)
                .starts_with("Rates   per second over 1.0 s\n")
        );
    }
}
