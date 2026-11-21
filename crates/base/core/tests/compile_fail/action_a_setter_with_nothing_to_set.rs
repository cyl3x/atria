use atria_core::definition::Action;

/// Sets it.
#[derive(Action)]
#[action(setter, target = id)]
struct SetLevel {
    /// The item.
    id: String,
}

fn main() {}
