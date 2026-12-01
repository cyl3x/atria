//! The `@atria` Slint library's hand-written files (`ui/`), embedded so the binary needs no files
//! beside it. How the sources reach a compiler is the caller's business.
//!
//! `@atria` is the library's directory: a config imports the framework's names from
//! `@atria/lib.slint` and a service's from the service's own file (`@atria/audio.slint`), so only
//! the files a config names are parsed. The framework owns the window types and the input elements
//! ([`FILES`]); each service crate owns its global's file, and the runtime generates `lib.slint`
//! and `lists.slint` from the definitions, and joins all of them into the library it hands the
//! compiler.

/// A file of the library.
#[derive(Debug, Clone, Copy)]
pub struct LibraryFile {
    /// Its path relative to the library's root, such as `window.slint`.
    pub path: &'static str,
    /// Its source.
    pub source: &'static str,
}

/// The files of the library that the framework owns.
pub const FILES: &[LibraryFile] = &[
    LibraryFile {
        path: "attempt.slint",
        source: include_str!("../ui/attempt.slint"),
    },
    LibraryFile {
        path: "availability.slint",
        source: include_str!("../ui/availability.slint"),
    },
    LibraryFile {
        path: "input.slint",
        source: include_str!("../ui/input.slint"),
    },
    LibraryFile {
        path: "pam.slint",
        source: include_str!("../ui/pam.slint"),
    },
    LibraryFile {
        path: "window.slint",
        source: include_str!("../ui/window.slint"),
    },
];

/// The framework's file at `path`, relative to the library's root.
pub fn file(path: &str) -> Option<&'static str> {
    FILES
        .iter()
        .find(|file| file.path == path)
        .map(|file| file.source)
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, fs, path::Path};

    use super::*;

    #[test]
    fn every_library_file_is_embedded() {
        let ui = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        let on_disk: BTreeSet<String> = fs::read_dir(ui)
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| entry.file_type().unwrap().is_file())
            .map(|entry| entry.file_name().into_string().unwrap())
            .filter(|name| {
                Path::new(name)
                    .extension()
                    .is_some_and(|extension| extension == "slint")
            })
            .collect();
        let embedded: BTreeSet<String> = FILES.iter().map(|file| file.path.to_owned()).collect();
        assert_eq!(on_disk, embedded);
        assert!(file("window.slint").is_some());
        assert!(file("lib.slint").is_none());
    }

    #[test]
    fn service_availability_lists_available_and_every_reason() {
        let source = file("availability.slint").unwrap();
        let declared: Vec<&str> = source
            .lines()
            .filter(|line| line.starts_with("    ") && !line.trim_start().starts_with("//"))
            .map(|line| line.trim().trim_end_matches(','))
            .collect();
        let expected: Vec<&str> = std::iter::once("available")
            .chain(atria_core::UnavailableReason::ALL.map(atria_core::UnavailableReason::variant))
            .collect();
        assert_eq!(declared, expected);
    }
}
