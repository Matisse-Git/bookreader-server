//! Runs as the Windows service "BookReaderServer" so it starts with the PC, before anyone signs in.

pub const NAME: &str = "BookReaderServer";
pub const DISPLAY: &str = "BookReader Server";

#[cfg(windows)]
mod imp {
    use super::{DISPLAY, NAME};
    use anyhow::{Context, Result};
    use std::ffi::OsString;
    use std::time::Duration;
    use windows_service::service::{
        ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode,
        ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
    };
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    use windows_service::{define_windows_service, service_dispatcher};

    define_windows_service!(ffi_service_main, service_main);

    pub fn dispatch() -> Result<()> {
        service_dispatcher::start(NAME, ffi_service_main).context("not started by the Windows service manager")
    }

    fn service_main(_args: Vec<OsString>) {
        if let Err(e) = run_service() {
            tracing::error!("service stopped with an error: {e:#}");
        }
    }

    fn status(state: ServiceState, accept: ServiceControlAccept, code: u32) -> ServiceStatus {
        ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accept,
            exit_code: ServiceExitCode::Win32(code),
            checkpoint: 0,
            wait_hint: Duration::from_secs(10),
            process_id: None,
        }
    }

    fn run_service() -> Result<()> {
        crate::recycle::AS_SERVICE.store(true, std::sync::atomic::Ordering::Relaxed);
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
        let (tx, mut rx) = tokio::sync::watch::channel(false);
        let handler = move |c| match c {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = tx.send(true);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        };
        let handle = service_control_handler::register(NAME, handler)?;
        handle.set_service_status(status(ServiceState::Running, ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN, 0))?;
        let res = rt.block_on(crate::server::run(crate::server::Options::default(), async move {
            let _ = rx.wait_for(|v| *v).await;
        }));
        if let Err(e) = &res {
            tracing::error!("{e:#}");
        }
        handle.set_service_status(status(ServiceState::StopPending, ServiceControlAccept::empty(), 0))?;
        rt.shutdown_timeout(Duration::from_secs(5));
        handle.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty(), if res.is_ok() { 0 } else { 1 }))?;
        Ok(())
    }

    pub fn install() -> Result<()> {
        let mgr = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)?;
        let info = ServiceInfo {
            name: NAME.into(),
            display_name: DISPLAY.into(),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: std::env::current_exe()?,
            launch_arguments: vec!["service-main".into()],
            dependencies: vec![],
            account_name: None, // LocalSystem
            account_password: None,
        };
        let access = ServiceAccess::QUERY_STATUS | ServiceAccess::CHANGE_CONFIG | ServiceAccess::START;
        let svc = match mgr.open_service(NAME, access) {
            Ok(s) => {
                s.change_config(&info)?;
                s
            }
            Err(_) => mgr.create_service(&info, access)?,
        };
        svc.set_description("Serves your manga and comics to BookReader on iPhone and iPad. Settings: http://localhost:7878")?;
        let restart = ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(10) };
        svc.update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86_400)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![restart.clone(), restart.clone(), restart]),
        })?;
        Ok(())
    }

    pub fn uninstall() -> Result<()> {
        let _ = stop();
        let mgr = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
        let svc = mgr.open_service(NAME, ServiceAccess::DELETE)?;
        svc.delete()?;
        Ok(())
    }

    pub fn start() -> Result<()> {
        let mgr = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
        let svc = mgr.open_service(NAME, ServiceAccess::START | ServiceAccess::QUERY_STATUS)?;
        if svc.query_status()?.current_state != ServiceState::Running {
            svc.start::<&str>(&[])?;
        }
        Ok(())
    }

    pub fn stop() -> Result<()> {
        let mgr = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
        let svc = mgr.open_service(NAME, ServiceAccess::STOP | ServiceAccess::QUERY_STATUS)?;
        if svc.query_status()?.current_state != ServiceState::Stopped {
            let _ = svc.stop();
            for _ in 0..60 {
                if svc.query_status()?.current_state == ServiceState::Stopped {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
pub use imp::{dispatch, install, start, stop, uninstall};

#[cfg(not(windows))]
pub fn dispatch() -> anyhow::Result<()> {
    anyhow::bail!("{DISPLAY} runs as a service on Windows only ({NAME})")
}
#[cfg(not(windows))]
pub use dispatch as install;
#[cfg(not(windows))]
pub use dispatch as uninstall;
#[cfg(not(windows))]
pub use dispatch as start;
#[cfg(not(windows))]
pub use dispatch as stop;
