use atria_core::definition::Action;

/// Sets it.
#[derive(Action)]
#[action(setter, target = none)]
struct Set(String, f32);

fn main() {}
