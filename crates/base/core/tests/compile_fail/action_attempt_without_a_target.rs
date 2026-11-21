use atria_core::definition::Action;

/// Launches it.
#[derive(Action)]
#[action(command, attempt)]
struct Launch {
    /// The item.
    id: String,
}

fn main() {}
