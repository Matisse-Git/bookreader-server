//! "Delete from PC" moves a series folder to the Recycle Bin. The service runs as SYSTEM, whose Recycle Bin
//! nobody sees, so when someone is signed in the move is done by a short helper started in their session.
use anyhow::{anyhow, Result};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub static AS_SERVICE: AtomicBool = AtomicBool::new(false);

pub fn recycle(path: &Path) -> Result<()> {
    #[cfg(windows)]
    if AS_SERVICE.load(Ordering::Relaxed) {
        match win::recycle_in_user_session(path) {
            Ok(()) => return Ok(()),
            Err(e) => tracing::warn!("no signed-in user to recycle for ({e:#}); using the system Recycle Bin"),
        }
    }
    trash::delete(path).map_err(|e| anyhow!("moving to the Recycle Bin failed: {e}"))
}

/// Entry point of the helper: `bookreader-server recycle <path>`.
pub fn helper(path: &Path) -> i32 {
    match trash::delete(path) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

#[cfg(windows)]
mod win {
    use anyhow::{bail, Result};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows_sys::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, GetExitCodeProcess, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
    };

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn recycle_in_user_session(path: &Path) -> Result<()> {
        let exe = std::env::current_exe()?;
        unsafe {
            let session = WTSGetActiveConsoleSessionId();
            if session == 0xFFFF_FFFF {
                bail!("nobody is signed in");
            }
            let mut token: HANDLE = std::ptr::null_mut();
            if WTSQueryUserToken(session, &mut token) == 0 {
                bail!("can’t get the signed-in user ({})", std::io::Error::last_os_error());
            }
            let mut env: *mut core::ffi::c_void = std::ptr::null_mut();
            CreateEnvironmentBlock(&mut env, token, 0);
            let mut cmd = wide(&format!("\"{}\" recycle \"{}\"", exe.display(), path.display()));
            let mut desktop = wide("winsta0\\default");
            let mut si: STARTUPINFOW = std::mem::zeroed();
            si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
            si.lpDesktop = desktop.as_mut_ptr();
            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
            let ok = CreateProcessAsUserW(
                token,
                std::ptr::null(),
                cmd.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                env,
                std::ptr::null(),
                &si,
                &mut pi,
            );
            if !env.is_null() {
                DestroyEnvironmentBlock(env);
            }
            CloseHandle(token);
            if ok == 0 {
                bail!("can’t start the helper ({})", std::io::Error::last_os_error());
            }
            WaitForSingleObject(pi.hProcess, 120_000);
            let mut code = 1u32;
            GetExitCodeProcess(pi.hProcess, &mut code);
            CloseHandle(pi.hProcess);
            CloseHandle(pi.hThread);
            if code != 0 {
                bail!("the helper couldn’t move it (exit {code})");
            }
            Ok(())
        }
    }
}
