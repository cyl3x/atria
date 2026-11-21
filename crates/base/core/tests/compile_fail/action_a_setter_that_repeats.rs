use atria_core::definition::Action;

/// Sets it.
#[derive(Action)]
#[action(setter, repeat, target = none)]
struct SetLevel {
    /// The level.
    level: i32,
}

fn main() {}
