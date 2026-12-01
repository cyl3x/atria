//! The log subscriber a binary installs: journald when the journal captures our output, stderr
//! otherwise. Levels come from `RUST_LOG`, `info` by default. Warnings and errors are also kept
//! for the IPC request `log`, which `atria report` prints, whatever `RUST_LOG` says.

use std::io::IsTerminal;

use tracing_subscriber::{
    EnvFilter, Layer, Registry, fmt, layer::SubscriberExt, util::SubscriberInitExt,
};

type Output = Box<dyn Layer<Registry> + Send + Sync>;

/// Installs the subscriber. Call once, first thing in a binary's `main`; a library never calls it.
pub fn init() {
    // test events are no log lines, whatever RUST_LOG says
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_unset| EnvFilter::new("info"))
        .add_directive(
            format!("{}=off", crate::test_events::TARGET)
                .parse()
                .unwrap_or_default(),
        );
    let (output, journald_error) = output();
    let recorder = crate::elements::testing_requested().then(crate::test_events::layer);
    let installed = Registry::default()
        .with(output.with_filter(filter))
        .with(recorder)
        .with(crate::recent_log::layer())
        .try_init();
    if let Some(error) = journald_error {
        tracing::warn!(
            error = &error as &dyn std::error::Error,
            "no journald, logging to stderr"
        );
    }
    if let Err(error) = installed {
        // only when a subscriber is already installed, which keeps logging working
        tracing::debug!(
            error = &error as &dyn std::error::Error,
            "log subscriber not installed"
        );
    }
}

/// Where log lines go, and why not to journald when it was meant to be.
fn output() -> (Output, Option<std::io::Error>) {
    let ansi = std::io::stderr().is_terminal();
    let stderr = || {
        fmt::layer()
            .with_writer(std::io::stderr)
            .with_ansi(ansi)
            .boxed()
    };
    if !stderr_is_journal(std::env::var("JOURNAL_STREAM").ok().as_deref()) {
        return (stderr(), None);
    }
    match tracing_journald::layer() {
        Ok(journald) => (journald.boxed(), None),
        Err(error) => (stderr(), Some(error)),
    }
}

/// Whether stderr is the journal stream systemd named in `JOURNAL_STREAM` (`device:inode`). The
/// variable is inherited by children whose stderr goes elsewhere, so its presence isn't enough.
fn stderr_is_journal(journal_stream: Option<&str>) -> bool {
    let Some((device, inode)) = journal_stream.and_then(|stream| stream.split_once(':')) else {
        return false;
    };
    let (Ok(device), Ok(inode)) = (device.parse::<u64>(), inode.parse::<u64>()) else {
        return false;
    };
    rustix::fs::fstat(std::io::stderr())
        .is_ok_and(|stat| stat.st_dev == device && stat.st_ino == inode)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_journal_stream_that_isnt_stderr_is_ignored() {
        assert!(!stderr_is_journal(None));
        assert!(!stderr_is_journal(Some("garbage")));
        assert!(!stderr_is_journal(Some("1:1")));
    }
}
