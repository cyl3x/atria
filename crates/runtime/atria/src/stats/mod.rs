//! The numbers behind `atria msg stats` and `check --stats`. Nothing here runs while nobody asks,
//! except [`mark`], which a load calls (a read of the allocator's counters and of
//! `/proc/self/statm`), and the read of anonymous memory around each window's creation.
//!
//! The counters live where the work happens (the renderer's frame, the services' updates, the
//! caches); this module reads them and puts them together.

pub(crate) mod procfs;

use atria_core::{HelperKind, ServiceMetrics};
use atria_ipc::{Cache, Config, Mark, Service, Stats, Task, WindowStats};

use crate::heap;

/// The heap and the anonymous resident memory now.
pub(crate) fn mark() -> Mark {
    Mark {
        heap: heap::usage().unwrap_or_default(),
        rss_anon: procfs::rss_anon(),
    }
}

/// The window as `namespace`, or `namespace@output` for one of a per-output kind.
pub(crate) fn label(window: &WindowStats) -> String {
    match &window.output {
        Some(output) if window.instances == atria_ipc::Instances::PerOutput => {
            format!("{}@{output}", window.namespace)
        }
        _ => window.namespace.clone(),
    }
}

/// What the programs the config runs cost now: their CPU is read from `/proc`, so this runs on
/// the blocking pool.
pub(crate) fn helpers() -> Vec<atria_ipc::Helper> {
    atria_core::helper_metrics()
        .into_iter()
        .map(|helper| atria_ipc::Helper {
            name: helper.name,
            kind: match helper.kind {
                HelperKind::Source => atria_ipc::HelperKind::Source,
                HelperKind::Script => atria_ipc::HelperKind::Script,
                HelperKind::Exec => atria_ipc::HelperKind::Exec,
            },
            runs: helper.runs,
            running: helper.running,
            lines: helper.lines,
            cpu_us: helper.cpu_us,
        })
        .collect()
}

/// The service counters as tasks, each with the running globals it fills: `service_of` names the
/// service behind a global, as the registry has it.
fn tasks(
    metrics: Vec<ServiceMetrics>,
    services: &[Service],
    service_of: &dyn Fn(&str) -> Option<&'static str>,
) -> Vec<Task> {
    metrics
        .into_iter()
        .map(|metrics| Task {
            globals: services
                .iter()
                .filter(|service| service_of(&service.global) == Some(metrics.name.as_str()))
                .map(|service| service.global.clone())
                .collect(),
            name: metrics.name,
            polls: metrics.polls,
            poll_us: metrics.poll_us,
            poll_max_us: metrics.poll_max_us,
            jobs: metrics.jobs,
            job_wall_us: metrics.job_wall_us,
            job_wall_max_us: metrics.job_wall_max_us,
            job_cpu_us: metrics.job_cpu_us,
            job_cpu_max_us: metrics.job_cpu_max_us,
            parts: metrics
                .parts
                .into_iter()
                .map(|part| atria_ipc::Part {
                    name: part.name,
                    runs: part.runs,
                })
                .collect(),
        })
        .collect()
}

/// Puts the parts together: what each window counts of a global goes to that global's service,
/// with the window's label. The process's numbers are read apart, off the UI thread.
pub(crate) fn assemble(
    config: Config,
    windows: Vec<WindowStats>,
    mut services: Vec<Service>,
    metrics: Vec<ServiceMetrics>,
    service_of: &dyn Fn(&str) -> Option<&'static str>,
    caches: Vec<Cache>,
) -> Stats {
    add_demand(&mut services, &windows);
    Stats {
        process: atria_ipc::Process::default(),
        config,
        windows,
        tasks: tasks(metrics, &services, service_of),
        services,
        helpers: Vec::new(),
        caches,
    }
}

/// Adds to each service what the `windows` count of its global, and which windows.
pub(crate) fn add_demand(services: &mut [Service], windows: &[WindowStats]) {
    for window in windows {
        for read in &window.demand {
            let Some((global, member)) = read.split_once('.') else {
                continue;
            };
            let Some(service) = services.iter_mut().find(|service| service.global == global) else {
                continue;
            };
            if !service.demand.iter().any(|known| known == member) {
                service.demand.push(member.to_owned());
            }
            let label = label(window);
            if !service.demanded_by.contains(&label) {
                service.demanded_by.push(label);
            }
        }
    }
}

/// The font database's families, from Slint's shared font context: the names fontique already
/// has from the system, so counting loads nothing. The faces of a family load on demand and
/// aren't counted.
pub(crate) fn fonts() -> Option<Cache> {
    i_slint_core::with_global_context(
        || Err(slint::PlatformError::NoPlatform),
        |context| {
            let mut fonts = context.font_context().borrow_mut();
            fonts.collection.family_names().count()
        },
    )
    .ok()
    .map(|families| Cache {
        name: "font families".into(),
        entries: u64::try_from(families).unwrap_or(u64::MAX),
        bytes: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(namespace: &str, output: Option<&str>, demand: &[&str]) -> WindowStats {
        WindowStats {
            namespace: namespace.into(),
            instances: if output.is_some() {
                atria_ipc::Instances::PerOutput
            } else {
                atria_ipc::Instances::Single
            },
            output: output.map(String::from),
            demand: demand.iter().map(|read| (*read).into()).collect(),
            ..WindowStats::default()
        }
    }

    fn service(global: &str) -> Service {
        Service {
            global: global.into(),
            ..Service::default()
        }
    }

    /// The registry's mapping of a test: two globals of `sample`, the clock's own.
    fn service_of(global: &str) -> Option<&'static str> {
        match global {
            "Sample" | "SampleExtra" => Some("sample"),
            "Clock" => Some("clock"),
            _ => None,
        }
    }

    #[test]
    fn globals_of_one_service_share_its_task_by_the_registry() {
        let stats = assemble(
            Config::default(),
            Vec::new(),
            vec![service("Sample"), service("Clock"), service("SampleExtra")],
            vec![ServiceMetrics {
                name: "sample".into(),
                ..ServiceMetrics::default()
            }],
            &service_of,
            Vec::new(),
        );
        assert_eq!(stats.tasks[0].globals, ["Sample", "SampleExtra"]);
    }

    #[test]
    fn what_windows_count_lands_on_the_service() {
        let stats = assemble(
            Config::default(),
            vec![
                window("bar", Some("DP-1"), &["Sample.load"]),
                window("bar", Some("DP-2"), &["Sample.load", "Other.x"]),
                window("panel", None, &["Sample.lookup"]),
                window("osd", None, &[]),
            ],
            vec![service("Sample"), service("Clock")],
            vec![ServiceMetrics {
                name: "sample".into(),
                polls: 4,
                ..ServiceMetrics::default()
            }],
            &service_of,
            Vec::new(),
        );
        let sample = &stats.services[0];
        assert_eq!(sample.demand, ["load", "lookup"]);
        assert_eq!(sample.demanded_by, ["bar@DP-1", "bar@DP-2", "panel"]);
        assert_eq!(stats.services[1].demand.len(), 0);
        assert_eq!(stats.tasks[0].globals, ["Sample"]);
        assert_eq!(stats.tasks[0].polls, 4);
    }
}
