mod admin;
mod anilist;
mod api;
mod auth;
mod backup;
mod config;
mod db;
mod formats;
mod media;
mod net;
mod pdf;
mod recycle;
mod scan;
mod server;
mod service;
mod session;
mod state;
mod update;
mod watch;

use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "bookreader-server", version, about = "Serves your manga and comics to BookReader on iPhone and iPad.")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run in this window (the default).
    Run {
        /// Where the database, cache and logs live.
        #[arg(long)]
        data: Option<PathBuf>,
        /// The book folder (each folder inside is a library).
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        port: Option<u16>,
    },
    /// Install, remove, start or stop the Windows service.
    Service {
        #[arg(value_parser = ["install", "uninstall", "start", "stop"])]
        action: String,
    },
    /// Used by Windows to start the service.
    #[command(hide = true)]
    ServiceMain,
    /// Show the saved settings, or change the book folder.
    Config {
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        data: Option<PathBuf>,
    },
    /// Move a folder to the Recycle Bin (the service starts this in your session).
    #[command(hide = true)]
    Recycle { path: PathBuf },
}

fn main() {
    let cli = Cli::parse();
    let code = match cli.cmd.unwrap_or(Cmd::Run { data: None, root: None, port: None }) {
        Cmd::Run { data, root, port } => {
            let rt = tokio::runtime::Runtime::new().expect("runtime");
            let opts = server::Options { data, root, port, console: true };
            report(rt.block_on(server::run(opts, async {
                let _ = tokio::signal::ctrl_c().await;
            })))
        }
        Cmd::ServiceMain => report(service::dispatch()),
        Cmd::Service { action } => report(match action.as_str() {
            "install" => service::install(),
            "uninstall" => service::uninstall(),
            "start" => service::start(),
            _ => service::stop(),
        }),
        Cmd::Config { root, data } => report((|| {
            let paths = config::Paths::new(data.unwrap_or_else(config::Paths::default_data));
            let mut cfg = config::Config::load_or_create(&paths)?;
            if let Some(r) = root {
                cfg.root = r;
                cfg.save(&paths)?;
            }
            println!("{}", serde_json::to_string_pretty(&cfg)?);
            Ok(())
        })()),
        Cmd::Recycle { path } => recycle::helper(&path),
    };
    std::process::exit(code);
}

fn report(r: anyhow::Result<()>) -> i32 {
    match r {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e:#}");
            1
        }
    }
}
