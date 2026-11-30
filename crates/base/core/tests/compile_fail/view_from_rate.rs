use atria_core::definition::View;

/// A view.
#[derive(Default, PartialEq, View)]
#[view(global = "Probe")]
struct ProbeView {
    /// Every one.
    #[view(rate = "60s")]
    items: Vec<u32>,
    /// The first of `items`.
    #[view(from = items)]
    first: Option<u32>,
}

fn main() {}
