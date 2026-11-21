//! `atria-lock-auth` for the tests of this crate: the same program, with `pam_start` reading its
//! stacks from the directory `$ATRIA_TEST_PAM_CONFDIR` names (through libpam's
//! `pam_start_confdir`), so that a test runs real PAM modules without a file in `/etc/pam.d`. The
//! `pam_start` defined here wins over libpam's for nonstick's call. Without the variable the
//! program fails every conversation. Built only with the `test-confdir` feature, which no shell
//! has.
#![expect(
    unsafe_code,
    reason = "an interposer for libpam's pam_start, which has no safe form"
)]

use std::ffi::{CString, c_char, c_int, c_void};
use std::process::ExitCode;

/// `PAM_SYSTEM_ERR`.
const SYSTEM_ERROR: c_int = 4;

unsafe extern "C" {
    fn pam_start_confdir(
        service: *const c_char,
        user: *const c_char,
        conversation: *const c_void,
        confdir: *const c_char,
        handle: *mut *mut c_void,
    ) -> c_int;
}

/// # Safety
///
/// The arguments are libpam's `pam_start`'s: nonstick passes valid ones.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pam_start(
    service: *const c_char,
    user: *const c_char,
    conversation: *const c_void,
    handle: *mut *mut c_void,
) -> c_int {
    let Some(directory) = std::env::var_os("ATRIA_TEST_PAM_CONFDIR")
        .and_then(|directory| CString::new(directory.into_encoded_bytes()).ok())
    else {
        return SYSTEM_ERROR;
    };
    // SAFETY: the arguments are those this function got, which are valid for libpam's own
    // `pam_start`, and `directory` is a NUL-terminated string that lives through the call.
    unsafe { pam_start_confdir(service, user, conversation, directory.as_ptr(), handle) }
}

fn main() -> ExitCode {
    atria_lock_pam::program::run(std::env::args_os().skip(1))
}
