use atria_core::definition::{Shape, View};

/// A row.
#[derive(Default, PartialEq, Shape)]
#[shape(name = "ProbeRow")]
struct Row {
    /// Its id.
    id: String,
}

/// A view.
#[derive(Default, PartialEq, View)]
#[view(global = "Probe")]
struct ProbeView {
    /// The rows.
    #[view(key = idd)]
    rows: Vec<Row>,
}

fn main() {}
