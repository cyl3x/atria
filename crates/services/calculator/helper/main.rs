//! The helper as `atria calculate` runs it, as a binary of its own for the tests.

fn main() -> std::io::Result<()> {
    atria_calculator::calculate()
}
