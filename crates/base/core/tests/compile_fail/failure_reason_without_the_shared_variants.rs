use atria_core::definition::{FailureReason, Shape};

/// Why it failed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Shape, FailureReason)]
enum ProbeFailureReason {
    /// It didn't.
    #[default]
    Failed,
    /// The service wasn't there.
    Unavailable,
}

fn main() {}
