//! BookReader Server, the program: opening it starts the server and puts its icon in the taskbar's
//! notification area; Exit stops the server. Click the icon for the status page. Like Plex, it opens when
//! you sign in unless you turn that off in its menu.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
#[allow(dead_code)]
#[path = "../config.rs"]
mod config;
#[cfg(windows)]
#[path = "../icon.rs"]
mod icon;

#[cfg(not(windows))]
fn main() {
    eprintln!("The BookReader Server icon is for Windows.");
}

#[cfg(windows)]
fn main() {
    app::main()
}

#[cfg(windows)]
mod app {
    use crate::config::{Config, Paths, DEFAULT_PORT, VERSION};
    use crate::icon;
    use serde_json::Value;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::mpsc::{self, Sender};
    use std::time::{Duration, Instant};
    use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
    use windows_service::service::{Service, ServiceAccess, ServiceState};
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_ANY};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetSystemMetrics, MessageBoxW, MsgWaitForMultipleObjects, PeekMessageW, TranslateMessage, MB_ICONWARNING, MB_OK, MSG, PM_REMOVE,
        QS_ALLINPUT, SM_CXSMICON, SW_SHOWNORMAL, WM_QUIT,
    };

    const SERVICE: &str = "BookReaderServer";
    const TITLE: &str = "BookReader Server";
    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const OUR_KEY: &str = r"Software\BookReader Server";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        // Used once to make installer\BookReader.ico.
        if let Some(i) = args.iter().position(|a| a == "--write-icon") {
            if let Some(path) = args.get(i + 1) {
                std::fs::write(path, icon::ico()).expect("writing the icon");
            }
            return;
        }
        let open_page = args.iter().any(|a| a == "--open");
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };

        // Opening the program means the server runs.
        let started = start_service();
        if !first_instance() {
            // Already open: opening it again shows the status page.
            match started {
                Ok(()) => open_when_ready(),
                Err(e) => message(&e),
            }
            return;
        }
        if let Err(e) = &started {
            message(e);
            if service_state().is_none() {
                return; // not installed
            }
        }
        if open_page {
            std::thread::spawn(open_when_ready);
        }
        first_run_autostart();
        run();
    }

    // MARK: - The icon and its menu

    #[derive(Clone, Default)]
    struct Status {
        service: Option<ServiceState>,
        /// From the server; None while it isn't answering.
        info: Option<Value>,
    }

    enum Msg {
        Status(Status),
        /// Start or restart finished.
        Done(Result<(), String>),
        /// Update check finished: Ok(true) when there's an update.
        Checked(Result<bool, String>),
        Stopped(Result<(), String>),
    }

    struct Ui {
        tray: TrayIcon,
        open: MenuItem,
        status: MenuItem,
        update: MenuItem,
        power: MenuItem,
        autostart: CheckMenuItem,
        quit: MenuItem,
        lit: Option<bool>,
        icon_size: u32,
        busy: Option<&'static str>,
        note: Option<(String, Instant)>,
        last: Status,
        running_since: Option<Instant>,
    }

    fn run() {
        let open = MenuItem::new("Open BookReader Server", true, None);
        let status = MenuItem::new("Starting…", false, None);
        let update = MenuItem::new("Check for Updates", false, None);
        let power = MenuItem::new("Restart Server", true, None);
        let autostart = CheckMenuItem::new("Start When I Sign In", true, autostart_enabled(), None);
        let quit = MenuItem::new("Stop Server and Exit", true, None);
        let menu = Menu::new();
        let sep = PredefinedMenuItem::separator();
        let sep2 = PredefinedMenuItem::separator();
        let sep3 = PredefinedMenuItem::separator();
        let _ = menu.append_items(&[&open, &sep, &status, &update, &power, &sep2, &autostart, &sep3, &quit]);

        let icon_size = (unsafe { GetSystemMetrics(SM_CXSMICON) }).clamp(16, 64) as u32;
        let tray = match TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip(TITLE)
            .with_icon(make_icon(icon_size, false))
            .build()
        {
            Ok(t) => t,
            Err(e) => {
                message(&format!("The BookReader Server icon couldn’t be shown ({e}). The server keeps running."));
                return;
            }
        };

        let (tx, rx) = mpsc::channel::<Msg>();
        let poll = tx.clone();
        std::thread::spawn(move || {
            loop {
                if poll.send(Msg::Status(read_status())).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        });

        let mut ui = Ui {
            tray,
            open,
            status,
            update,
            power,
            autostart,
            quit,
            lit: None,
            icon_size,
            busy: None,
            note: None,
            last: Status::default(),
            running_since: None,
        };
        ui.render();

        loop {
            unsafe {
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 250, QS_ALLINPUT);
                let mut msg: MSG = std::mem::zeroed();
                while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if msg.message == WM_QUIT {
                        return;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            while let Ok(e) = TrayIconEvent::receiver().try_recv() {
                if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                    if ui.server_up() {
                        open_status_page();
                    }
                }
            }
            while let Ok(e) = MenuEvent::receiver().try_recv() {
                ui.menu(&e.id, &tx);
            }
            while let Ok(m) = rx.try_recv() {
                match m {
                    Msg::Status(s) => {
                        let running = s.service == Some(ServiceState::Running);
                        if running && ui.last.service != Some(ServiceState::Running) {
                            ui.running_since = Some(Instant::now());
                        }
                        ui.last = s;
                    }
                    Msg::Done(r) => {
                        ui.busy = None;
                        ui.running_since = Some(Instant::now());
                        if let Err(e) = r {
                            message_async(e);
                        }
                    }
                    Msg::Checked(r) => {
                        ui.busy = None;
                        match r {
                            Ok(true) => {}
                            Ok(false) => ui.note = Some((format!("Up to Date ({VERSION})"), Instant::now())),
                            Err(e) => ui.note = Some((e, Instant::now())),
                        }
                    }
                    Msg::Stopped(Ok(())) => return, // dropping the icon removes it
                    Msg::Stopped(Err(e)) => {
                        ui.busy = None;
                        message_async(e);
                    }
                }
            }
            ui.render();
        }
    }

    impl Ui {
        fn server_up(&self) -> bool {
            self.last.info.is_some()
        }

        fn update(&self) -> Option<&Value> {
            self.last.info.as_ref().and_then(|i| i.get("update")).filter(|u| !u.is_null())
        }

        fn menu(&mut self, id: &tray_icon::menu::MenuId, tx: &Sender<Msg>) {
            if id == self.open.id() {
                open_status_page();
            } else if id == self.update.id() {
                let tx = tx.clone();
                if self.update().is_some() {
                    // The installer closes this icon, updates and starts the server; the server reopens the icon.
                    std::thread::spawn(move || {
                        if http("POST", "/admin/api/tray/install", Duration::from_secs(10)).is_err() {
                            let _ = tx.send(Msg::Checked(Err("The Update Couldn’t Start".into())));
                        }
                    });
                } else {
                    self.busy = Some("Checking for Updates…");
                    std::thread::spawn(move || {
                        let r = http("POST", "/admin/api/tray/check", Duration::from_secs(30))
                            .map(|v| v.get("update").is_some_and(|u| !u.is_null()))
                            .map_err(|_| "Couldn’t Check for Updates".to_string());
                        let _ = tx.send(Msg::Status(read_status()));
                        let _ = tx.send(Msg::Checked(r));
                    });
                }
            } else if id == self.power.id() {
                let stopped = matches!(self.last.service, Some(ServiceState::Stopped) | None);
                self.busy = Some(if stopped { "Starting…" } else { "Restarting…" });
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let r = if stopped { start_service() } else { stop_service().and_then(|_| start_service()) };
                    let _ = tx.send(Msg::Done(r));
                });
            } else if id == self.autostart.id() {
                set_autostart(self.autostart.is_checked());
            } else if id == self.quit.id() {
                self.busy = Some("Stopping…");
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(Msg::Stopped(stop_service()));
                });
            }
        }

        fn render(&mut self) {
            if self.note.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(8)) {
                self.note = None;
            }
            let up = self.server_up();
            let state = if let Some(b) = self.busy {
                b.to_string()
            } else {
                match self.last.service {
                    None => "Not Installed".into(),
                    Some(ServiceState::Stopped) => "Server Stopped".into(),
                    Some(ServiceState::StartPending) => "Starting…".into(),
                    Some(ServiceState::StopPending) => "Stopping…".into(),
                    Some(ServiceState::Running) if up => "Server Running".into(),
                    Some(ServiceState::Running) if self.running_since.is_some_and(|t| t.elapsed() < Duration::from_secs(45)) => "Starting…".into(),
                    Some(ServiceState::Running) => "Server Not Responding".into(),
                    Some(_) => "Server Paused".into(),
                }
            };
            self.status.set_text(&state);
            let _ = self.tray.set_tooltip(Some(format!("{TITLE} {VERSION}\n{state}")));

            let idle = self.busy.is_none();
            self.open.set_enabled(up);
            let stopped = matches!(self.last.service, Some(ServiceState::Stopped) | None);
            self.power.set_text(if stopped { "Start Server" } else { "Restart Server" });
            self.power.set_enabled(idle && self.last.service.is_some());
            self.quit.set_enabled(idle);

            let (text, enabled) = if let Some((note, _)) = &self.note {
                (note.clone(), false)
            } else if let Some(u) = self.update() {
                let version = u.get("version").and_then(Value::as_str).unwrap_or("");
                if u.get("installing").and_then(Value::as_bool).unwrap_or(false) {
                    match u.get("progress").and_then(Value::as_u64) {
                        Some(p) => (format!("Downloading Update… {p}%"), false),
                        None => ("Installing Update…".into(), false),
                    }
                } else if u.get("error").is_some_and(|e| !e.is_null()) {
                    (format!("Update to {version} Failed — Try Again"), idle && up)
                } else {
                    (format!("Install Update {version}"), idle && up)
                }
            } else {
                ("Check for Updates".into(), idle && up)
            };
            self.update.set_text(&text);
            self.update.set_enabled(enabled);

            if self.lit != Some(up) {
                self.lit = Some(up);
                let _ = self.tray.set_icon(Some(make_icon(self.icon_size, up)));
            }
        }
    }

    fn make_icon(size: u32, lit: bool) -> Icon {
        Icon::from_rgba(icon::rgba(size, if lit { icon::ACCENT } else { icon::GREY }), size, size).expect("icon")
    }

    // MARK: - The service

    fn describe(e: windows_service::Error) -> String {
        if let windows_service::Error::Winapi(io) = &e {
            match io.raw_os_error() {
                Some(5) => return "Windows didn’t allow BookReader Server to start or stop the server. Install BookReader Server again to fix this.".into(),
                Some(1060) => return "BookReader Server isn’t installed properly. Run the installer again.".into(),
                _ => {}
            }
        }
        format!("BookReader Server couldn’t control the server: {e}")
    }

    fn open_service(access: ServiceAccess) -> Result<Service, String> {
        let mgr = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).map_err(describe)?;
        mgr.open_service(SERVICE, access).map_err(describe)
    }

    fn service_state() -> Option<ServiceState> {
        open_service(ServiceAccess::QUERY_STATUS).ok()?.query_status().ok().map(|s| s.current_state)
    }

    fn wait_for(svc: &Service, state: ServiceState, secs: u64) {
        let until = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < until {
            if svc.query_status().is_ok_and(|s| s.current_state == state) {
                return;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    fn start_service() -> Result<(), String> {
        let svc = open_service(ServiceAccess::START | ServiceAccess::QUERY_STATUS)?;
        let state = svc.query_status().map_err(describe)?.current_state;
        if state == ServiceState::StopPending {
            wait_for(&svc, ServiceState::Stopped, 30);
        }
        if matches!(state, ServiceState::Running | ServiceState::StartPending) {
            return Ok(());
        }
        svc.start::<&str>(&[]).map_err(describe)
    }

    fn stop_service() -> Result<(), String> {
        let svc = open_service(ServiceAccess::STOP | ServiceAccess::QUERY_STATUS)?;
        if svc.query_status().map_err(describe)?.current_state == ServiceState::Stopped {
            return Ok(());
        }
        svc.stop().map_err(describe)?;
        wait_for(&svc, ServiceState::Stopped, 30);
        Ok(())
    }

    // MARK: - Talking to the server

    fn port() -> u16 {
        let path = Paths::new(Paths::default_data()).config();
        std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Config>(&t).ok()).map(|c| c.port).unwrap_or(DEFAULT_PORT)
    }

    /// A request to the server on this PC (the tray endpoints only answer loopback requests for "localhost").
    fn http(method: &str, path: &str, timeout: Duration) -> Result<Value, ()> {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port()));
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(800)).map_err(|_| ())?;
        s.set_read_timeout(Some(timeout)).map_err(|_| ())?;
        s.set_write_timeout(Some(Duration::from_secs(2))).map_err(|_| ())?;
        write!(s, "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").map_err(|_| ())?;
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).map_err(|_| ())?;
        let text = String::from_utf8_lossy(&buf);
        let (head, body) = text.split_once("\r\n\r\n").ok_or(())?;
        if !head.starts_with("HTTP/1.1 200") {
            return Err(());
        }
        serde_json::from_str(body).map_err(|_| ())
    }

    fn read_status() -> Status {
        let service = service_state();
        let info = if service == Some(ServiceState::Running) { http("GET", "/admin/api/tray", Duration::from_secs(3)).ok() } else { None };
        Status { service, info }
    }

    fn open_status_page() {
        let url = wide(&format!("http://localhost:{}/", port()));
        unsafe { ShellExecuteW(std::ptr::null_mut(), wide("open").as_ptr(), url.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
    }

    /// Opens the status page once the server answers (it takes a moment after starting).
    fn open_when_ready() {
        let until = Instant::now() + Duration::from_secs(30);
        while Instant::now() < until && http("GET", "/admin/api/tray", Duration::from_secs(2)).is_err() {
            std::thread::sleep(Duration::from_millis(500));
        }
        open_status_page();
    }

    // MARK: - Windows bits

    /// One icon per signed-in person.
    fn first_instance() -> bool {
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, wide("Local\\BookReaderServerTray").as_ptr());
            !h.is_null() && GetLastError() != ERROR_ALREADY_EXISTS
            // The handle stays open until the program exits.
        }
    }

    fn message(text: &str) {
        unsafe { MessageBoxW(std::ptr::null_mut(), wide(text).as_ptr(), wide(TITLE).as_ptr(), MB_OK | MB_ICONWARNING) };
    }

    fn message_async(text: String) {
        std::thread::spawn(move || message(&text));
    }

    fn reg_exists(key: &str, value: &str) -> bool {
        unsafe {
            RegGetValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(value).as_ptr(), RRF_RT_ANY, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == 0
        }
    }

    fn reg_set(key: &str, value: &str, data: &str) {
        let data = wide(data);
        unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(value).as_ptr(), REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32);
        }
    }

    fn autostart_enabled() -> bool {
        reg_exists(RUN_KEY, TITLE)
    }

    fn set_autostart(on: bool) {
        if on {
            if let Ok(exe) = std::env::current_exe() {
                reg_set(RUN_KEY, TITLE, &format!("\"{}\"", exe.display()));
            }
        } else {
            unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(RUN_KEY).as_ptr(), wide(TITLE).as_ptr()) };
        }
    }

    /// The first time someone opens it, it starts when they sign in (they can turn that off in the menu).
    fn first_run_autostart() {
        if !reg_exists(OUR_KEY, "AutostartChosen") {
            set_autostart(true);
            reg_set(OUR_KEY, "AutostartChosen", "1");
        }
    }
}
