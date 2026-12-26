use crate::error::NetError;
use std::ffi::CStr;

/// Login name of `uid` from the user database; the number when the database has no entry.
pub(crate) fn user_name(uid: u32) -> String {
    account_of_uid(uid).map_or_else(|| uid.to_string(), |(name, _)| name)
}

/// The login name and the home directory of `uid` from the user database; `None` when it has no
/// entry.
pub fn account_of_uid(uid: u32) -> Option<(String, std::path::PathBuf)> {
    let mut buf = vec![0 as libc::c_char; 4096];
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            uid as libc::uid_t,
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() || pwd.pw_name.is_null() {
        return None;
    }
    let text = |p: *const libc::c_char| match p.is_null() {
        true => String::new(),
        false => unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned(),
    };
    Some((text(pwd.pw_name), text(pwd.pw_dir).into()))
}

/// Login name of the effective user of this process.
pub(crate) fn current_user() -> Result<String, NetError> {
    Ok(user_name(unsafe { libc::geteuid() }))
}

/// The uid of login `name` from the user database, `None` when there is no such user.
pub(crate) fn uid_of(name: &str) -> Option<u32> {
    let name = std::ffi::CString::new(name).ok()?;
    let mut buf = vec![0 as libc::c_char; 4096];
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwnam_r(
            name.as_ptr(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut result,
        )
    };
    (rc == 0 && !result.is_null()).then_some(pwd.pw_uid)
}
