//! What capturing costs, in a headless session of the scale to measure, from a release build.
//! Prints; asserts nothing. A measurement, so the end-to-end check does not run it:
//! `headless run cargo test --release -p atria-protocols --test capture_cost -- --ignored --nocapture`.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

#[path = "fake/mod.rs"]
mod fake;

use std::time::Duration;

use atria_core::definition::{AttemptValue, Length};
use atria_e2e::Session;
use atria_protocols::view::capture::{self, PreviewEvery};
use atria_protocols::{CaptureTarget, OutputId, OutputsState, StillStatus};
use atria_test_support::until as until_snapshot;
use fake::{Command, until};
use tokio::task::LocalSet;

fn output_target(name: &str) -> CaptureTarget {
    CaptureTarget::Output(OutputId(name.into()))
}

/// The first output's name and the size of its current mode.
fn first_output(state: &OutputsState) -> (String, u32, u32) {
    let head = state.heads.iter().find(|head| head.enabled).unwrap();
    let mode = head
        .modes
        .iter()
        .find(|mode| Some(&mode.id) == head.current_mode.as_ref());
    let mode = mode.unwrap();
    (head.id.0.clone(), mode.width, mode.height)
}

fn proc_kib(field: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix(field))
        .and_then(|rest| {
            rest.trim_start_matches(':')
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .unwrap_or(0)
}

/// User and system CPU time of the process so far, in clock ticks (100 a second).
fn cpu_ticks() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let rest = stat.rsplit(')').next().unwrap();
    let fields: Vec<&str> = rest.split_whitespace().collect();
    fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap()
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "measurement: needs a headless session and a release build"]
async fn measure_capture_cost() {
    LocalSet::new().run_until(measure()).await;
}

#[expect(
    clippy::too_many_lines,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    reason = "a script that prints what it measured; the numbers are far below the limits"
)]
async fn measure() {
    let session = Session::require();
    let mut running = fake::start(&session.display_socket()).await;
    running.commands.send(Command::WantOutputs(true));
    let state = until(&mut running.states.outputs, |state| !state.heads.is_empty()).await;
    let (name, width, height) = first_output(&state);
    let target = output_target(&name);
    println!("output {name}: {width}x{height}");
    let (ticks, started) = (cpu_ticks(), std::time::Instant::now());
    tokio::time::sleep(Duration::from_secs(3)).await;
    println!(
        "outputs only: {} ticks in {:?}",
        cpu_ticks() - ticks,
        started.elapsed()
    );

    running.commands.send(Command::WantStill(true));
    until(&mut running.states.capture, |state| {
        state.supported == Some(true)
    })
    .await;
    // memory: a still held, and the peak while it was taken
    tokio::time::sleep(Duration::from_millis(500)).await;
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    let before = proc_kib("VmRSS");
    running.commands.send(Command::CaptureStill(target.clone()));
    until(&mut running.states.capture, |state| {
        state.status == StillStatus::Ready && state.still.is_some()
    })
    .await;
    let held = proc_kib("VmRSS");
    let peak = proc_kib("VmHWM");
    println!(
        "still memory: held +{} KiB, peak +{} KiB (frame is {} KiB)",
        held.saturating_sub(before),
        peak.saturating_sub(before),
        u64::from(width) * u64::from(height) * 4 / 1024
    );
    let path = session.dir().join("measure.png");
    let started = std::time::Instant::now();
    running.commands.send(Command::SaveStill {
        path: path.clone(),
        region: None,
    });
    assert_eq!(
        running.ended::<capture::Save>("Capture").await,
        AttemptValue::DONE
    );
    println!(
        "save as PNG: {:?}, {} KiB",
        started.elapsed(),
        std::fs::metadata(&path).unwrap().len() / 1024
    );
    std::fs::remove_file(&path).unwrap();
    running.commands.send(Command::DiscardStill);
    until(&mut running.states.capture, |state| {
        state.status == StillStatus::Idle
    })
    .await;
    running.commands.send(Command::WantStill(false));
    tokio::time::sleep(Duration::from_millis(500)).await;
    println!(
        "after dropping the still: {} KiB from before",
        proc_kib("VmRSS") as i64 - before as i64
    );

    running.commands.send(Command::WantStill(true));
    until(&mut running.states.capture, |state| {
        state.supported == Some(true)
    })
    .await;
    let mut times = Vec::new();
    for _ in 0..12 {
        let started = std::time::Instant::now();
        running.commands.send(Command::CaptureStill(target.clone()));
        until(&mut running.states.capture, |state| {
            state.status == StillStatus::Ready && state.still.is_some()
        })
        .await;
        times.push(started.elapsed());
        running.commands.send(Command::DiscardStill);
        until(&mut running.states.capture, |state| {
            state.status == StillStatus::Idle
        })
        .await;
    }
    times.sort();
    running.commands.send(Command::WantStill(false));
    println!(
        "still request to image: min {:?}, median {:?}, max {:?}",
        times[0], times[6], times[11]
    );

    // previews: CPU per frame at the fastest rate (100 ms), one output
    for size in [(160, 90), (320, 180), (640, 360), (1280, 720)] {
        running.commands.send(Command::SetPreviewSize {
            width: size.0,
            height: size.1,
        });
        running
            .commands
            .send(Command::WantPreviewInterval(Some(Duration::from_millis(
                100,
            ))));
        running
            .commands
            .send(Command::WantPreviews(vec![target.clone()]));
        let ask = PreviewEvery {
            target: fake::target_ref(&target),
            width: Length(f64::from(size.0)),
            height: Length(f64::from(size.1)),
            interval: Duration::from_millis(100),
            window_scale: 1.0,
        };
        until_snapshot(&mut running.snapshot, |snapshot| {
            snapshot
                .answer_of(&ask)
                .is_some_and(|answer| answer.0.is_some())
        })
        .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let (ticks, started) = (cpu_ticks(), std::time::Instant::now());
        tokio::time::sleep(Duration::from_secs(10)).await;
        let (used, elapsed) = (cpu_ticks() - ticks, started.elapsed());
        let frames = elapsed.as_millis() / 100;
        println!(
            "previews at {}x{}: {} ticks over {:?} = {:.2} ms CPU per frame ({} frames at most)",
            size.0,
            size.1,
            used,
            elapsed,
            used as f64 * 10.0 / frames as f64,
            frames
        );
        running.commands.send(Command::WantPreviews(Vec::new()));
    }
    // nothing wanted: nothing runs
    let (ticks, started) = (cpu_ticks(), std::time::Instant::now());
    tokio::time::sleep(Duration::from_secs(5)).await;
    println!(
        "nothing wanted: {} ticks in {:?}",
        cpu_ticks() - ticks,
        started.elapsed()
    );
    running.shutdown().await;
}
