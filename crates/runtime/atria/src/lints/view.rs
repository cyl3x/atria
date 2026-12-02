//! The config as the rules read it: plain data, no compiler types.

use std::path::PathBuf;

use atria_core::Place;

/// A place in one of the config's files, which `Files` indexes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct At {
    pub(crate) file: usize,
    pub(crate) place: Place,
}

pub(crate) struct Files {
    pub(crate) files: Vec<File>,
}

pub(crate) struct File {
    pub(crate) path: PathBuf,
    /// The config's own file, not the library's and not the generated root.
    pub(crate) config: bool,
    /// Empty unless `config`: the allow comments are read from it.
    pub(crate) text: String,
}
