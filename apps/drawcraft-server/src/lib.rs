//! DrawCraft self-hosted sync server: HTTP API (`axum`) over an embedded `redb` database.
//!
//! The server is headless. [`ServerRuntime`] runs it on a background thread (used by the
//! `serve` command and by integration tests); the admin commands open the database directly
//! through [`open_db_in_dir`] while no server holds it.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

pub mod app;
pub mod auth;
pub mod config;
pub mod db;
pub mod search;
pub mod sync_routes;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::Duration;

use tokio::sync::oneshot;

use crate::app::{AppState, build_router};
use crate::config::{ServerConfig, ServerOptions, db_path_in, ensure_data_dir_and_meta};
use crate::db::{DbError, ServerDb};

/// How often expired trashed accounts and tokens are purged.
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Explains a bind failure in operator terms.
pub fn format_bind_error(addr: SocketAddr, err: &std::io::Error) -> String {
    match err.kind() {
        std::io::ErrorKind::AddrInUse => format!(
            "address {addr} is already in use; stop the other server or choose another --bind address"
        ),
        std::io::ErrorKind::PermissionDenied => format!(
            "permission denied binding {addr}; use a port above 1024 or run with the required privileges"
        ),
        _ => format!("failed to bind {addr}: {err}"),
    }
}

/// Explains a database open failure (most often: another server process holds the file).
pub fn format_db_open_error(path: &Path, err: &DbError) -> String {
    let text = err.to_string();
    if text.contains("already open") || text.contains("locked") {
        format!(
            "database `{}` is in use by another process; stop the running server first",
            path.display()
        )
    } else {
        format!("failed to open database `{}`: {text}", path.display())
    }
}

/// Opens (and migrates) the database of `data_dir` for admin commands.
pub fn open_db_in_dir(data_dir: &Path) -> Result<ServerDb, String> {
    ensure_data_dir_and_meta(data_dir)?;
    let path = db_path_in(data_dir);
    ServerDb::open(&path).map_err(|e| format_db_open_error(&path, &e))
}

/// Facts about a running server.
#[derive(Clone, Debug)]
pub struct RunningServerInfo {
    pub local_addr: SocketAddr,
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub registration_open: bool,
}

/// A server running on its own thread with a multi-threaded tokio runtime.
pub struct ServerRuntime {
    info: RunningServerInfo,
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl ServerRuntime {
    /// Validates `opts`, opens the database, binds the address and starts serving.
    /// Bind and database errors are returned synchronously.
    pub fn start(opts: ServerOptions) -> Result<Self, String> {
        let config = ServerConfig::from_options(opts)?;
        let db = open_db_in_dir(&config.data_dir)?;
        let std_listener = std::net::TcpListener::bind(config.bind_addr)
            .map_err(|e| format_bind_error(config.bind_addr, &e))?;
        std_listener
            .set_nonblocking(true)
            .map_err(|e| format!("failed to configure listener: {e}"))?;
        let local_addr = std_listener
            .local_addr()
            .map_err(|e| format!("failed to read bound address: {e}"))?;
        let info = RunningServerInfo {
            local_addr,
            data_dir: config.data_dir.clone(),
            db_path: config.db_path(),
            registration_open: config.registration_open,
        };
        let (tx, rx) = oneshot::channel();
        let thread = std::thread::Builder::new()
            .name("drawcraft-server".to_string())
            .spawn(move || run_server(std_listener, db, config, rx))
            .map_err(|e| format!("failed to start server thread: {e}"))?;
        Ok(Self {
            info,
            shutdown: Some(tx),
            thread: Some(thread),
        })
    }

    pub fn info(&self) -> &RunningServerInfo {
        &self.info
    }

    /// `http://<bound address>` as clients use it.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.info.local_addr)
    }

    /// Requests a graceful shutdown and waits until in-flight requests finished and the
    /// database was closed.
    pub fn stop(mut self) -> Result<(), String> {
        self.shutdown_and_join()
    }

    /// Blocks until the server stops on its own (Ctrl+C / SIGTERM inside the runtime).
    pub fn wait(mut self) -> Result<(), String> {
        let result = match self.thread.take() {
            Some(handle) => handle
                .join()
                .map_err(|_| "server thread panicked".to_string())?,
            None => Ok(()),
        };
        self.shutdown = None;
        result
    }

    fn shutdown_and_join(&mut self) -> Result<(), String> {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        match self.thread.take() {
            Some(handle) => handle
                .join()
                .map_err(|_| "server thread panicked".to_string())?,
            None => Ok(()),
        }
    }
}

impl Drop for ServerRuntime {
    fn drop(&mut self) {
        if let Err(err) = self.shutdown_and_join() {
            log::error!("Server shutdown failed: {err}");
        }
    }
}

async fn shutdown_signal(stop: oneshot::Receiver<()>) {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = stop => {}
        () = ctrl_c => log::info!("Interrupt received, shutting down."),
        () = terminate => log::info!("Terminate signal received, shutting down."),
    }
}

fn run_maintenance(db: &ServerDb) {
    match db.cleanup_expired_trashed_users() {
        Ok(0) => {}
        Ok(n) => log::info!("Purged {n} expired account(s) from the Trash."),
        Err(e) => log::warn!("Trash purge failed: {e}"),
    }
    match db.prune_expired_tokens() {
        Ok(0) => {}
        Ok(n) => log::debug!("Removed {n} expired token(s)."),
        Err(e) => log::warn!("Token pruning failed: {e}"),
    }
}

fn run_server(
    std_listener: std::net::TcpListener,
    db: ServerDb,
    config: ServerConfig,
    stop: oneshot::Receiver<()>,
) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("drawcraft-server-worker")
        .build()
        .map_err(|e| format!("failed to start async runtime: {e}"))?;
    let result = runtime.block_on(async move {
        let listener = tokio::net::TcpListener::from_std(std_listener)
            .map_err(|e| format!("failed to adopt listener: {e}"))?;
        let state = AppState::new(db.clone(), config);
        let router = build_router(state);
        let maintenance_db = db.clone();
        let maintenance = tokio::spawn(async move {
            let mut tick = tokio::time::interval(MAINTENANCE_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let db = maintenance_db.clone();
                let _ = tokio::task::spawn_blocking(move || run_maintenance(&db)).await;
            }
        });
        let served = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown_signal(stop))
        .await
        .map_err(|e| format!("server error: {e}"));
        maintenance.abort();
        served
    });
    // Dropping the runtime ends every task; the last `ServerDb` clone closes the database.
    runtime.shutdown_timeout(Duration::from_secs(5));
    result
}
