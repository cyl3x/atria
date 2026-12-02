//! The adapter from the compiler's object tree to the view. This is the only file that imports
//! the compiler's types, which a Slint upgrade may change.

use i_slint_compiler::{
    diagnostics::{ByteFormat, SourceFile, SourceLocation},
    source_path::SourcePath,
};

use atria_core::Place;

use super::view::{At, File, Files};
use crate::config;

/// The files the places point into, indexed in the order they are first met.
pub(super) struct Places {
    root: SourcePath,
    pub(super) files: Files,
    paths: Vec<SourcePath>,
}

impl Places {
    pub(super) fn new(root: &SourcePath) -> Self {
        Self {
            root: root.clone(),
            files: Files { files: Vec::new() },
            paths: Vec::new(),
        }
    }

    /// `None` without a file or a native path.
    pub(super) fn at(&mut self, location: &SourceLocation) -> Option<At> {
        let file = self.file(location.source_file.as_ref()?)?;
        Some(At {
            file,
            place: config::place(location)?,
        })
    }

    /// A place of no extent, at byte `offset` of `file`.
    pub(super) fn at_offset(&mut self, file: &SourceFile, offset: usize) -> Option<At> {
        let (line, column) = file.line_column(offset, ByteFormat::Utf8);
        Some(At {
            file: self.file(file)?,
            place: Place {
                start: offset,
                end: offset,
                line,
                column,
            },
        })
    }

    fn file(&mut self, file: &SourceFile) -> Option<usize> {
        let path = file.path();
        if let Some(index) = self.paths.iter().position(|known| known == path) {
            return Some(index);
        }
        let native = path.as_native_path()?;
        let config = config::is_config_file(path) && *path != self.root;
        self.paths.push(path.clone());
        self.files.files.push(File {
            path: native.to_owned(),
            config,
            text: if config {
                file.source().unwrap_or_default().to_owned()
            } else {
                String::new()
            },
        });
        Some(self.paths.len() - 1)
    }
}
