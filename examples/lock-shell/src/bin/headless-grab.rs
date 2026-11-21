//! `headless-grab [--greedy]`: a client that takes the keyboard from whatever has it, for walks of
//! what a lock does when another client grabs the keyboard (docs/testing.md, "Walks"). It maps an
//! overlay layer surface with exclusive keyboard interactivity, which sway gives the keyboard
//! also while the session is locked; with `--greedy` it maps again each time it loses the
//! keyboard. It runs until it is ended, and only in a headless session: the kit's own check.

use std::io::Write as _;
use std::process::ExitCode;

use atria_e2e::Session;

fn main() -> ExitCode {
    let mut arguments = std::env::args().skip(1);
    let greedy = match (arguments.next().as_deref(), arguments.next()) {
        (None, None) => false,
        (Some("--greedy"), None) => true,
        _ => {
            writeln!(std::io::stderr(), "usage: headless-grab [--greedy]").unwrap_or_default();
            return ExitCode::FAILURE;
        }
    };
    let session = Session::require();
    let _surface = if greedy {
        session.open_greedy_overlay("headless-grab")
    } else {
        session.open_overlay("headless-grab")
    };
    // a closed pipe means nobody waits for the line
    writeln!(
        std::io::stdout(),
        "grabbing{}",
        if greedy { " greedily" } else { "" }
    )
    .unwrap_or_default();
    // ended by a signal, which takes the connection and the surface with it
    loop {
        std::thread::park();
    }
}
