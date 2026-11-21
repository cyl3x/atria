use atria_core::definition::Action;

/// Launches it.
#[derive(Action)]
#[action(command, target = id)]
struct Launch {
    /// The item.
    id: String,
}

fn main() {}
