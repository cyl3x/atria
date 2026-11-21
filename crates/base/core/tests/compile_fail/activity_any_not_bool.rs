use atria_core::definition::Activity;

/// Holds.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
struct ProbeHold {
    /// How many.
    #[join(any)]
    limit: u32,
}

fn main() {}
