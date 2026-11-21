use atria_core::definition::Action;

/// Sets a level.
#[derive(Action)]
#[action(setter, attempt, target = idd)]
struct SetLevel {
    /// The item.
    id: String,
    /// The level.
    level: i32,
}

fn main() {}
