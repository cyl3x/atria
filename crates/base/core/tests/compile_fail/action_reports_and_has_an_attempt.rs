use atria_core::definition::Action;

/// Starts it.
#[derive(Action)]
#[action(command, target = none, attempt)]
struct Start;

/// Starts it again.
#[derive(Action)]
#[action(command, target = none, attempt, reports = Start)]
struct StartAgain;

fn main() {}
