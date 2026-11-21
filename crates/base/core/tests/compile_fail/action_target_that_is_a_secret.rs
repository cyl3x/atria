use atria_core::Secret;
use atria_core::definition::Action;

/// Answers a request.
#[derive(Action)]
#[action(command, no_wait, attempt, target = password)]
struct Answer {
    /// The password.
    password: Secret,
}

fn main() {}
