use atria_core::definition::Action;

/// Opens it.
#[derive(Action)]
#[action(command, activates)]
struct Open {
    id: String,
}

fn main() {}
