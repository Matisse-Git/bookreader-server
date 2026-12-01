//! Addresses the app can reach this PC at, Bonjour advertising, and the pairing code + QR.
use crate::db::now_ms;
use crate::state::{AppState, Pairing};
use serde::Serialize;
use std::net::{IpAddr, Ipv4Addr};
use std::process::Command;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub fn lan_ips() -> Vec<Ipv4Addr> {
    let mut out: Vec<Ipv4Addr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.ip() {
            IpAddr::V4(v4) if v4.is_private() && !i.is_loopback() => Some(v4),
            _ => None,
        })
        .collect();
    // prefer the usual home ranges
    out.sort_by_key(|ip| match ip.octets() {
        [192, 168, ..] => 0,
        [10, ..] => 1,
        _ => 2,
    });
    out.dedup();
    out
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Tailscale {
    pub dns_name: Option<String>,
    pub ip: Option<String>,
}

static TS_CACHE: Mutex<Option<(Instant, Tailscale)>> = Mutex::new(None);

fn tailscale_exe() -> Option<std::path::PathBuf> {
    let candidates = [
        std::path::PathBuf::from("C:\\Program Files\\Tailscale\\tailscale.exe"),
        std::path::PathBuf::from("C:\\Program Files (x86)\\Tailscale\\tailscale.exe"),
    ];
    candidates.into_iter().find(|p| p.exists()).or_else(|| Some("tailscale".into()))
}

/// Reads this PC's tailnet name from the Tailscale CLI (cached for a minute).
pub fn tailscale() -> Tailscale {
    if let Some((t, v)) = TS_CACHE.lock().unwrap().as_ref() {
        if t.elapsed() < Duration::from_secs(60) {
            return v.clone();
        }
    }
    let mut v = Tailscale::default();
    if let Some(exe) = tailscale_exe() {
        let mut cmd = Command::new(exe);
        cmd.args(["status", "--json"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        if let Ok(out) = cmd.output() {
            if let Ok(j) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                let me = &j["Self"];
                v.dns_name = me["DNSName"].as_str().map(|s| s.trim_end_matches('.').to_string()).filter(|s| !s.is_empty());
                v.ip = me["TailscaleIPs"].as_array().and_then(|a| a.iter().filter_map(|x| x.as_str()).find(|s| !s.contains(':')).map(String::from));
            }
        }
    }
    if v.ip.is_none() {
        // no CLI: find the 100.64.0.0/10 interface address
        v.ip = if_addrs::get_if_addrs().unwrap_or_default().into_iter().find_map(|i| match i.ip() {
            IpAddr::V4(a) if a.octets()[0] == 100 && (64..128).contains(&a.octets()[1]) => Some(a.to_string()),
            _ => None,
        });
    }
    *TS_CACHE.lock().unwrap() = Some((Instant::now(), v.clone()));
    v
}

#[derive(Clone, Debug, Serialize)]
pub struct Addresses {
    pub lan: Vec<String>,
    pub tailscale: Option<String>,
    pub tailscale_ip: Option<String>,
}

pub fn addresses(port: u16) -> Addresses {
    let ts = tailscale();
    Addresses {
        lan: lan_ips().into_iter().map(|ip| format!("{ip}:{port}")).collect(),
        tailscale: ts.dns_name.map(|d| format!("{d}:{port}")),
        tailscale_ip: ts.ip.map(|ip| format!("{ip}:{port}")),
    }
}

/// The current pairing code, made fresh when missing or expired (valid 10 minutes).
pub fn pairing(st: &AppState, renew: bool) -> Pairing {
    let mut p = st.pairing.lock();
    let now = now_ms();
    if renew || p.as_ref().is_none_or(|x| x.expires < now) {
        let mut b = [0u8; 4];
        rand::fill(&mut b);
        let n = u32::from_le_bytes(b) % 1_000_000;
        *p = Some(Pairing { code: format!("{n:06}"), expires: now + 10 * 60 * 1000 });
    }
    p.clone().unwrap()
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// What the QR code carries: both addresses, so it works at home and over Tailscale.
pub fn pair_url(st: &AppState, code: &str) -> String {
    let cfg = st.cfg.read().clone();
    let a = addresses(cfg.port);
    let mut url = format!("bookreader://pair?v=1&id={}&name={}&code={}", enc(&cfg.server_id), enc(&cfg.name), code);
    if let Some(l) = a.lan.first() {
        url += &format!("&lan={}", enc(l));
    }
    if let Some(t) = a.tailscale.as_ref().or(a.tailscale_ip.as_ref()) {
        url += &format!("&ts={}", enc(t));
    }
    url
}

pub fn qr_svg(data: &str) -> String {
    match qrcode::QrCode::new(data.as_bytes()) {
        Ok(code) => code.render::<qrcode::render::svg::Color>().min_dimensions(220, 220).quiet_zone(true).build(),
        Err(_) => String::new(),
    }
}

/// Advertises `_bookreader._tcp` so the app finds the server on the same Wi-Fi.
pub fn advertise(st: &Arc<AppState>) -> Option<mdns_sd::ServiceDaemon> {
    let cfg = st.cfg.read().clone();
    let ips: Vec<IpAddr> = lan_ips().into_iter().map(IpAddr::V4).collect();
    if ips.is_empty() {
        return None;
    }
    let daemon = mdns_sd::ServiceDaemon::new().ok()?;
    let host = format!("{}.local.", cfg.name.replace(' ', "-"));
    let props = [("id", cfg.server_id.as_str()), ("name", cfg.name.as_str()), ("version", crate::config::VERSION)];
    let info = mdns_sd::ServiceInfo::new("_bookreader._tcp.local.", &cfg.name, &host, &ips[..], cfg.port, &props[..]).ok()?;
    match daemon.register(info) {
        Ok(()) => Some(daemon),
        Err(e) => {
            tracing::warn!("Bonjour advertising failed: {e}");
            None
        }
    }
}
