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
#[action(command, reports = Start, target = id)]
struct StartNamed {
    /// The item.
    id: String,
}

fn main() {}
