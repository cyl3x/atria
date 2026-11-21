use atria_core::Secret;
use atria_core::definition::Action;

/// Answers a prompt.
#[derive(Action)]
#[action(command)]
struct Answer {
    /// The answer.
    text: Secret,
}

/// Answers a request with its values.
#[derive(Action)]
#[action(command)]
struct AnswerAll {
    /// The values.
    values: Vec<Secret>,
}

fn main() {}
