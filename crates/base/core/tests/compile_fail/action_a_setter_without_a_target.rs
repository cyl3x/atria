use atria_core::definition::Action;

/// Sets it.
#[derive(Action)]
#[action(setter)]
struct SetLevel {
    /// The level.
    level: i32,
}

fn main() {}
