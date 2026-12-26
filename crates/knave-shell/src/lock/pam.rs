//! Minimal `libpam` authentication helper for `knave lock`.
//!
//! Secrets stay in `Zeroizing<String>` and are only passed to the PAM
//! conversation buffer allocated with `libc::calloc` (which `libpam` frees).

use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    path::Path,
    ptr,
};

use zeroize::Zeroizing;

const PAM_SUCCESS: c_int = 0;
const PAM_DISALLOW_NULL_AUTHTOK: c_int = 1;
const PAM_AUTH_ERR: c_int = 7;
const PAM_USER_UNKNOWN: c_int = 10;
const PAM_MAXTRIES: c_int = 11;
const PAM_AUTHINFO_UNAVAIL: c_int = 9;
const PAM_CONV_ERR: c_int = 19;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

type PamConvFn = unsafe extern "C" fn(
    num_msg: c_int,
    msg: *mut *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int;

#[repr(C)]
struct PamConv {
    conv: Option<PamConvFn>,
    appdata_ptr: *mut c_void,
}

enum PamHandle {}

#[link(name = "pam")]
unsafe extern "C" {
    fn pam_start(
        service_name: *const c_char,
        user: *const c_char,
        pam_conversation: *const PamConv,
        pamh: *mut *mut PamHandle,
    ) -> c_int;
    fn pam_authenticate(pamh: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_acct_mgmt(pamh: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_end(pamh: *mut PamHandle, pam_status: c_int) -> c_int;
}

struct ConvData {
    password: Zeroizing<String>,
    used: bool,
}

unsafe extern "C" fn pam_conversation(
    num_msg: c_int,
    msg: *mut *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int {
    if num_msg <= 0 || msg.is_null() || resp.is_null() || appdata_ptr.is_null() {
        return PAM_CONV_ERR;
    }
    let count = num_msg as usize;
    let responses =
        unsafe { libc::calloc(count, std::mem::size_of::<PamResponse>()) }.cast::<PamResponse>();
    if responses.is_null() {
        return PAM_CONV_ERR;
    }
    let data = unsafe { &mut *appdata_ptr.cast::<ConvData>() };
    for i in 0..count {
        let message_ptr = unsafe { *msg.add(i) };
        if message_ptr.is_null() {
            unsafe { free_responses(responses, count) };
            return PAM_CONV_ERR;
        }
        let style = unsafe { (*message_ptr).msg_style };
        match style {
            PAM_PROMPT_ECHO_OFF => {
                let bytes = if !data.used {
                    data.used = true;
                    data.password.as_bytes()
                } else {
                    b""
                };
                let buf = unsafe { libc::calloc(bytes.len() + 1, 1) }.cast::<c_char>();
                if buf.is_null() {
                    unsafe { free_responses(responses, count) };
                    return PAM_CONV_ERR;
                }
                if !bytes.is_empty() {
                    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), buf.cast(), bytes.len()) };
                }
                unsafe {
                    (*responses.add(i)).resp = buf;
                    (*responses.add(i)).resp_retcode = 0;
                }
            }
            PAM_ERROR_MSG | PAM_TEXT_INFO => {}
            PAM_PROMPT_ECHO_ON => {
                unsafe { free_responses(responses, count) };
                return PAM_CONV_ERR;
            }
            _ => {
                unsafe { free_responses(responses, count) };
                return PAM_CONV_ERR;
            }
        }
    }
    unsafe { *resp = responses };
    PAM_SUCCESS
}

unsafe fn free_responses(responses: *mut PamResponse, count: usize) {
    for i in 0..count {
        let r = unsafe { (*responses.add(i)).resp };
        if !r.is_null() {
            let len = unsafe { libc::strlen(r) };
            unsafe {
                ptr::write_bytes(r, 0, len);
                libc::free(r.cast());
            }
        }
    }
    unsafe { libc::free(responses.cast()) };
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PamError {
    Denied,
    MaxTries,
    Unavailable(String),
}

/// Returns the PAM service name to use for authentication.
///
/// Prefers `knave-lock` when installed; falls back to `login` so the lock
/// screen works out of the box on standard Linux distributions.
pub fn service_name() -> &'static str {
    if Path::new("/etc/pam.d/knave-lock").is_file() {
        "knave-lock"
    } else {
        "login"
    }
}

/// Returns the current effective username.
pub fn current_username() -> Result<String, String> {
    let uid = unsafe { libc::geteuid() };
    let pwd = unsafe { libc::getpwuid(uid) };
    if pwd.is_null() || unsafe { (*pwd).pw_name.is_null() } {
        return Err("could not determine current username".into());
    }
    let name = unsafe { CStr::from_ptr((*pwd).pw_name) };
    name.to_str()
        .map(str::to_owned)
        .map_err(|_| "current username is not valid UTF-8".into())
}

/// Authenticate `username` with `password` through PAM.
pub fn authenticate(username: &str, password: Zeroizing<String>) -> Result<(), PamError> {
    let service = service_name();
    let c_service =
        CString::new(service).map_err(|_| PamError::Unavailable("invalid PAM service".into()))?;
    let c_user =
        CString::new(username).map_err(|_| PamError::Unavailable("invalid username".into()))?;
    let mut conv_data = ConvData {
        password,
        used: false,
    };
    let conv = PamConv {
        conv: Some(pam_conversation),
        appdata_ptr: (&mut conv_data as *mut ConvData).cast(),
    };
    let mut handle: *mut PamHandle = ptr::null_mut();
    let start_rc = unsafe { pam_start(c_service.as_ptr(), c_user.as_ptr(), &conv, &mut handle) };
    if start_rc != PAM_SUCCESS || handle.is_null() {
        return Err(PamError::Unavailable(format!(
            "pam_start({service}) failed with code {start_rc}"
        )));
    }
    let auth_rc = unsafe { pam_authenticate(handle, PAM_DISALLOW_NULL_AUTHTOK) };
    let final_rc = if auth_rc == PAM_SUCCESS {
        let acct_rc = unsafe { pam_acct_mgmt(handle, 0) };
        if acct_rc == PAM_SUCCESS {
            PAM_SUCCESS
        } else {
            acct_rc
        }
    } else {
        auth_rc
    };
    unsafe { pam_end(handle, final_rc) };
    match final_rc {
        PAM_SUCCESS => Ok(()),
        PAM_MAXTRIES => Err(PamError::MaxTries),
        PAM_AUTH_ERR | PAM_USER_UNKNOWN => Err(PamError::Denied),
        PAM_AUTHINFO_UNAVAIL => Err(PamError::Unavailable(
            "authentication service unavailable".into(),
        )),
        code => Err(PamError::Unavailable(format!(
            "PAM authentication failed with code {code}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_username_is_non_empty() {
        let user = current_username().unwrap();
        assert!(!user.is_empty());
    }

    #[test]
    fn pam_conversation_supplies_password_once_and_zeroes_on_free() {
        let prompt = CString::new("Password: ").unwrap();
        let message = PamMessage {
            msg_style: PAM_PROMPT_ECHO_OFF,
            msg: prompt.as_ptr(),
        };
        let mut msg_ptrs = [&message as *const PamMessage, &message as *const PamMessage];
        let mut data = ConvData {
            password: Zeroizing::new("s3cr3t".into()),
            used: false,
        };
        let mut resp: *mut PamResponse = ptr::null_mut();
        let rc = unsafe {
            pam_conversation(
                2,
                msg_ptrs.as_mut_ptr(),
                &mut resp,
                (&mut data as *mut ConvData).cast(),
            )
        };
        assert_eq!(rc, PAM_SUCCESS);
        assert!(!resp.is_null());
        unsafe {
            let first = CStr::from_ptr((*resp).resp).to_str().unwrap();
            let second = CStr::from_ptr((*resp.add(1)).resp).to_str().unwrap();
            assert_eq!(first, "s3cr3t");
            assert_eq!(second, "");
            free_responses(resp, 2);
        }
    }
}
