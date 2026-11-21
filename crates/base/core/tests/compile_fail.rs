//! The messages the derives and `#[service]` give for input they refuse, one case per file in
//! `tests/compile_fail/` with its expected output beside it. `TRYBUILD=overwrite` writes the
//! expected output anew.

#[test]
fn wrong_input_is_refused_with_a_message() {
    trybuild::TestCases::new().compile_fail("tests/compile_fail/*.rs");
}
