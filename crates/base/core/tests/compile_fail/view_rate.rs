use atria_core::definition::View;

/// A view.
#[derive(Default, PartialEq, View)]
#[view(global = "Probe")]
struct ProbeView {
    /// A number.
    #[view(rate = "fast")]
    count: u32,
}

fn main() {}
