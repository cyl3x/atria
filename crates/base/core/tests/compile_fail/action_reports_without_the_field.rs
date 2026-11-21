use atria_core::definition::Action;

/// Starts it.
#[derive(Action)]
#[action(command, target = id, attempt)]
struct Start {
    /// The item.
    id: String,
}

/// Starts it by name.
#[derive(Action)]
#[action(command, reports = Start)]
struct StartNamed {
    /// The item's name.
    name: String,
}

fn main() {}
