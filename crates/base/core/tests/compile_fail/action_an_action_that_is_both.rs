use atria_core::definition::Action;

/// Does it.
#[derive(Action)]
#[action(setter, command)]
struct Launch {
    /// The item.
    id: String,
}

fn main() {}
