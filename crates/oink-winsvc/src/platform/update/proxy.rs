//! The proxy of the logged-in user, for the service's own update transfers.
//!
//! The service runs as LocalSystem, whose Internet settings are empty. Someone
//! who reaches the release host only through a proxy has set it for their own
//! account, so the service reads it there. No address arrives over the update
//! pipe. Only HTTPS passes through the proxy, and the manifest signature and
//! the package hash are checked on the received bytes as before: a wrong proxy
//! can make an update fail, and nothing else.
use super::super::{prelogin, security, wide};
use super::pipe;
use oink_update::fetch::Proxy;
use std::ptr;
use windows_sys::Win32::System::Registry::{HKEY_USERS, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};

/// The proxy of the first logged-in user who has one turned on. A proxy set by
/// an automatic configuration script is not read.
pub(super) fn of_logged_in_user() -> Option<Proxy> {
    pipe::sessions().ok()?.into_iter().find_map(|id| {
        let sid = security::user_sid(id).and_then(|sid| prelogin::sid_string(&sid)).ok()?;
        let settings = wide(&format!(
            r"{sid}\Software\Microsoft\Windows\CurrentVersion\Internet Settings"
        ));
        enabled(&settings)
            .then(|| server(&settings))
            .flatten()
            .and_then(|server| Proxy::for_https(&server))
    })
}
fn enabled(settings: &[u16]) -> bool {
    let (mut value, mut size) = (0u32, size_of::<u32>() as u32);
    // SAFETY: read-only query of a loaded user hive into one DWORD of the stated size.
    let code = unsafe {
        RegGetValueW(
            HKEY_USERS,
            settings.as_ptr(),
            wide("ProxyEnable").as_ptr(),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    code == 0 && value != 0
}
fn server(settings: &[u16]) -> Option<String> {
    let mut text = [0u16; 1024];
    let mut size = size_of_val(&text) as u32;
    // SAFETY: read-only query of a loaded user hive; bounded UTF-16 output.
    let code = unsafe {
        RegGetValueW(
            HKEY_USERS,
            settings.as_ptr(),
            wide("ProxyServer").as_ptr(),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            text.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (code == 0).then(|| String::from_utf16_lossy(&text[..(size as usize / 2).saturating_sub(1)]))
}
