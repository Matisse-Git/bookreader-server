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
    use std::path::Path;
    use std::time::Duration;

    pub fn recycle_in_user_session(path: &Path) -> Result<()> {
        let exe = std::env::current_exe()?;
        let code = crate::session::run_as_user(&format!("\"{}\" recycle \"{}\"", exe.display(), path.display()), Some(Duration::from_secs(120)))?;
        if code != 0 {
            bail!("the helper couldn’t move it (exit {code})");
        }
        Ok(())
    }
}
