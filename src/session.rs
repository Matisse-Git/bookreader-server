//! The service runs as SYSTEM in session 0, where nothing is visible. Things the signed-in person should
//! see or own (their Recycle Bin, the tray icon) are started as them, in their session.
use anyhow::Result;
use std::time::Duration;

/// Runs `cmd` as the person signed in at the PC. With `wait`, waits for it and returns its exit code.
#[cfg(windows)]
pub fn run_as_user(cmd: &str, wait: Option<Duration>) -> Result<u32> {
    use anyhow::bail;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows_sys::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, GetExitCodeProcess, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
    };

    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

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
        let mut cmd = wide(cmd);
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
            bail!("can’t start it ({})", std::io::Error::last_os_error());
        }
        let mut code = 0u32;
        if let Some(wait) = wait {
            WaitForSingleObject(pi.hProcess, wait.as_millis().min(u32::MAX as u128) as u32);
            code = 1;
            GetExitCodeProcess(pi.hProcess, &mut code);
        }
        CloseHandle(pi.hProcess);
        CloseHandle(pi.hThread);
        Ok(code)
    }
}

#[cfg(not(windows))]
pub fn run_as_user(_cmd: &str, _wait: Option<Duration>) -> Result<u32> {
    anyhow::bail!("only on Windows")
}

/// Starts the tray icon for whoever is signed in, a moment after the service starts (it quits at once
/// if one is already running). Nobody signed in yet: Windows starts it when they sign in.
pub fn start_tray_soon() {
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(3));
        let tray = crate::config::exe_dir().join("bookreader-tray.exe");
        if !tray.exists() {
            return;
        }
        if let Err(e) = run_as_user(&format!("\"{}\"", tray.display()), None) {
            tracing::info!("tray icon not started: {e:#}");
        }
    });
}
