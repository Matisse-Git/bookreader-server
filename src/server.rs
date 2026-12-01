//! Starts everything: database, scanner, watcher, Bonjour, backups, update checks, AniList and the web server.
use crate::config::{Config, Paths};
use crate::state::AppState;
use anyhow::{Context, Result};
use axum::extract::DefaultBodyLimit;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Default, Clone)]
pub struct Options {
    pub data: Option<PathBuf>,
    pub root: Option<PathBuf>,
    pub port: Option<u16>,
    /// Console mode also logs to the terminal.
    pub console: bool,
}

fn init_logging(paths: &Paths, console: bool) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    use tracing_subscriber::prelude::*;
    let filter = tracing_subscriber::EnvFilter::try_from_env("BOOKREADER_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,tower_http=warn,mdns_sd=warn,pdfium_render=warn"));
    let appender = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("server")
        .filename_suffix("log")
        .max_log_files(14)
        .build(paths.logs())
        .ok();
    let (file_layer, guard) = match appender {
        Some(a) => {
            let (nb, guard) = tracing_appender::non_blocking(a);
            (Some(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(nb)), Some(guard))
        }
        None => (None, None),
    };
    let console_layer = console.then(tracing_subscriber::fmt::layer);
    let _ = tracing_subscriber::registry().with(filter).with(file_layer).with(console_layer).try_init();
    guard
}

pub async fn run(opts: Options, shutdown: impl Future<Output = ()> + Send + 'static) -> Result<()> {
    let paths = Paths::new(opts.data.clone().unwrap_or_else(Paths::default_data));
    paths.ensure()?;
    let _guard = init_logging(&paths, opts.console);
    let mut cfg = Config::load_or_create(&paths)?;
    let mut changed = false;
    if let Some(r) = opts.root.clone() {
        changed |= cfg.root != r;
        cfg.root = r;
    }
    if let Some(p) = opts.port {
        changed |= cfg.port != p;
        cfg.port = p;
    }
    if changed {
        cfg.save(&paths)?;
    }
    tracing::info!("BookReader Server {} starting; books in {}, data in {}", crate::config::VERSION, cfg.root.display(), paths.data.display());
    let db = crate::db::Db::open(&paths.db())?;
    let port = cfg.port;
    let st = AppState::new(cfg, paths, db);

    tokio::spawn(crate::scan::run(st.clone()));
    tokio::spawn(crate::watch::run(st.clone()));
    tokio::spawn(crate::backup::run(st.clone()));
    tokio::spawn(crate::update::run(st.clone()));
    tokio::spawn(crate::anilist::run(st.clone()));
    {
        let s = st.clone();
        tokio::spawn(async move {
            loop {
                let s2 = s.clone();
                let _ = tokio::task::spawn_blocking(move || crate::media::prune_cache(&s2)).await;
                tokio::time::sleep(std::time::Duration::from_secs(12 * 3600)).await;
            }
        });
    }
    let mdns = crate::net::advertise(&st);

    let app = crate::api::routes().merge(crate::admin::routes()).layer(DefaultBodyLimit::disable()).with_state(st.clone());
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr).await.with_context(|| format!("port {port} is in use; is another copy running?"))?;
    tracing::info!("listening on http://localhost:{port}");
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).with_graceful_shutdown(shutdown).await?;
    if let Some(d) = mdns {
        let _ = d.shutdown();
    }
    tracing::info!("stopped");
    Ok(())
}
