//! What the protocols globals declare: each view, its actions, asks, activities and the
//! projection from the published [`ProtocolsState`](crate::ProtocolsState). The files of
//! `ui/` are generated from them.

pub mod capture;
pub mod clipboard;
pub mod gamma;
pub mod input_method;
pub mod outputs;
pub mod toplevels;
pub mod workspaces;

use atria_core::UnavailableReason;

/// Why a global that needs a protocol can't work: the compositor hasn't said whether it has it
/// (`supported` is `None`), or lacks it. `None` when it has it.
pub(crate) fn needs_protocol(supported: Option<bool>) -> Option<UnavailableReason> {
    match supported {
        Some(true) => None,
        Some(false) => Some(UnavailableReason::NotSupported),
        None => Some(UnavailableReason::Starting),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_protocol_is_missing_or_not_yet_known() {
        assert_eq!(needs_protocol(Some(true)), None);
        assert_eq!(
            needs_protocol(Some(false)),
            Some(UnavailableReason::NotSupported)
        );
        assert_eq!(needs_protocol(None), Some(UnavailableReason::Starting));
    }
}
