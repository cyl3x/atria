use atria_core::definition::failure_reason;

/// Why a call failed.
#[failure_reason(not_here = "Nothing is.")]
enum ProbeFailureReason {}

fn main() {}
