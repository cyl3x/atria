use atria_core::definition::Action;

/// Pokes it.
#[derive(Action)]
#[action(command, window_point)]
struct Poke {
    x: i32,
    y: i32,
}

fn main() {}
