use atria_core::definition::View;

/// A view.
#[derive(Default, PartialEq, View)]
#[view(global = "Probe")]
struct ProbeView {
    count: u32,
}

fn main() {}
