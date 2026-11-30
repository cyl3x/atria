//! `InputRegion` (`tests/e2e/input-region`): a click outside the regions reaches the window
//! below, one inside is taken, also for an element nested in others and one that moves.

use atria_e2e::{Shell, expect, repo};

use super::SHELL;

#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn a_click_outside_an_input_region_reaches_the_window_below_and_one_inside_is_taken() {
    let shell = Shell::start(SHELL, repo("crates/runtime/atria/tests/e2e/input-region"));
    let below = shell.window("test-input-below");
    let over = shell.window("test-input-over");
    expect(&over).to_be_shown();
    expect(&below).to_be_shown();
    let pointer = shell.pointer();

    // the inner element is at 350,240 to 450,320 of the output, in an outer one at 300,200
    pointer.move_to(400, 280);
    pointer.click();
    expect(over.id("over-clicks")).to_have_text("1");
    expect(below.id("below-clicks")).to_have_text("0");

    // the click moved the element 150 px right: its old place is the window below's again, and
    // so is the outer element's, which isn't a region
    pointer.move_to(400, 280);
    pointer.click();
    expect(below.id("below-clicks")).to_have_text("1");
    pointer.move_to(320, 210);
    pointer.click();
    expect(below.id("below-clicks")).to_have_text("2");

    pointer.move_to(550, 280);
    pointer.click();
    expect(over.id("over-clicks")).to_have_text("2");
    expect(below.id("below-clicks")).to_have_text("2");
}
