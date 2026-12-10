//! `drawcraft-server` command line: `serve` (default) plus offline admin commands.
//!
//! Admin commands open the database directly, so they run while the server is stopped.
//! Every admin mutation is written to the audit log target `drawcraft_server::audit`.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use drawcraft_server::config::{
    DEFAULT_ACCESS_TTL_HOURS, DEFAULT_BIND_ADDR, DEFAULT_DATA_DIR, DEFAULT_MAX_NOTEBOOK_MB,
    DEFAULT_REFRESH_TTL_DAYS, ServerOptions, db_path_in,
};
use drawcraft_server::db::{ACCOUNT_TRASH_RETENTION_DAYS, ServerDb};
use drawcraft_server::{ServerRuntime, open_db_in_dir};

#[derive(Debug, Parser)]
#[command(
    name = "drawcraft-server",
    version,
    about = "Self-hosted DrawCraft sync server"
)]
struct Cli {
    /// Directory holding the database and server metadata.
    #[arg(long, global = true, env = "DRAWCRAFT_DATA_DIR", default_value = DEFAULT_DATA_DIR)]
    data_dir: PathBuf,

    #[command(subcommand)]
    command: Option<Command>,

    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Debug, Clone, Args)]
struct ServeArgs {
    /// Address to listen on. Use a reverse proxy with TLS for anything beyond the local machine.
    #[arg(long, global = true, env = "DRAWCRAFT_BIND", default_value = DEFAULT_BIND_ADDR)]
    bind: SocketAddr,

    /// Refuse new account registrations.
    #[arg(long, global = true, env = "DRAWCRAFT_REGISTRATION_CLOSED")]
    registration_closed: bool,

    /// Access token lifetime in hours (1..8760).
    #[arg(long, global = true, env = "DRAWCRAFT_ACCESS_TTL_HOURS", default_value_t = DEFAULT_ACCESS_TTL_HOURS)]
    access_ttl_hours: u64,

    /// Refresh token lifetime in days (1..3650).
    #[arg(long, global = true, env = "DRAWCRAFT_REFRESH_TTL_DAYS", default_value_t = DEFAULT_REFRESH_TTL_DAYS)]
    refresh_ttl_days: u64,

    /// Largest accepted notebook in MiB (1..512).
    #[arg(long, global = true, env = "DRAWCRAFT_MAX_NOTEBOOK_MB", default_value_t = DEFAULT_MAX_NOTEBOOK_MB)]
    max_notebook_mb: usize,

    /// Allowed browser origin (repeatable or comma-separated). `*` only on loopback binds.
    #[arg(
        long = "cors-origin",
        global = true,
        env = "DRAWCRAFT_CORS_ORIGINS",
        value_delimiter = ','
    )]
    cors_origins: Vec<String>,

    /// Disable `POST /auth/check-email` (it reveals whether an email is registered).
    #[arg(long, global = true, env = "DRAWCRAFT_DISABLE_EMAIL_CHECK")]
    disable_email_check: bool,

    /// Accept aggregate counts of unsynced local accounts from clients (off by default).
    #[arg(long, global = true, env = "DRAWCRAFT_LOCAL_DISCOVERY")]
    local_discovery: bool,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the HTTP server (default).
    Serve,
    /// Print database statistics.
    Status,
    /// List accounts (use --trash for the account Trash).
    Users {
        #[arg(long)]
        trash: bool,
    },
    /// Set a new password, or generate a temporary one the user must replace.
    ResetPassword {
        /// User id, email or username.
        user: String,
        /// New password; omitted: a temporary password is generated and printed.
        #[arg(long)]
        password: Option<String>,
        /// With --password: the user must change it at next sign-in.
        #[arg(long)]
        temporary: bool,
    },
    /// Move an account to the 30-day Trash (or delete it at once with --permanent).
    DeleteUser {
        /// User id, email or username.
        user: String,
        /// Delete the account and all of its notebooks immediately. Cannot be undone.
        #[arg(long)]
        permanent: bool,
    },
    /// Restore an account from the Trash.
    RestoreUser {
        /// User id, email or username.
        user: String,
    },
    /// Permanently delete accounts whose Trash retention has ended.
    CleanupTrash,
    /// Apply pending database schema migrations.
    Migrate {
        /// Report what would change without writing.
        #[arg(long)]
        dry_run: bool,
    },
}

fn serve(data_dir: PathBuf, args: ServeArgs) -> Result<(), String> {
    let mut opts = ServerOptions::new(data_dir, args.bind);
    opts.registration_open = !args.registration_closed;
    opts.access_ttl_hours = args.access_ttl_hours;
    opts.refresh_ttl_days = args.refresh_ttl_days;
    opts.max_notebook_mb = args.max_notebook_mb;
    opts.cors_origins = args.cors_origins;
    opts.email_check_enabled = !args.disable_email_check;
    opts.local_discovery = args.local_discovery;
    if !args.bind.ip().is_loopback() {
        log::warn!(
            "Listening on {} (not loopback). Put the server behind a TLS reverse proxy; tokens and notebooks travel in clear text otherwise.",
            args.bind
        );
    }
    let runtime = ServerRuntime::start(opts)?;
    let info = runtime.info().clone();
    log::info!(
        "DrawCraft server {} listening on http://{} (database {}, registration {})",
        env!("CARGO_PKG_VERSION"),
        info.local_addr,
        info.db_path.display(),
        if info.registration_open {
            "open"
        } else {
            "closed"
        }
    );
    runtime.wait()?;
    log::info!("Server stopped.");
    Ok(())
}

fn print_status(db: &ServerDb) -> Result<(), String> {
    let s = db.stats().map_err(|e| e.to_string())?;
    println!("users:              {}", s.user_count);
    println!("users in trash:     {}", s.trashed_user_count);
    println!("notebooks:          {}", s.active_notebook_count);
    println!("deleted tombstones: {}", s.deleted_tombstone_count);
    println!("active sign-ins:    {}", s.active_session_count);
    Ok(())
}

fn print_users(db: &ServerDb, trash: bool) -> Result<(), String> {
    if trash {
        let rows = db.list_trashed_users().map_err(|e| e.to_string())?;
        if rows.is_empty() {
            println!("The account Trash is empty.");
        }
        for u in rows {
            println!(
                "{}  {}  notebooks={}  purge_at_ms={}",
                u.user_id,
                u.account_label(),
                u.notebook_count,
                u.expires_at_ms
            );
        }
        return Ok(());
    }
    let rows = db.list_users().map_err(|e| e.to_string())?;
    if rows.is_empty() {
        println!("No accounts.");
    }
    for u in rows {
        println!(
            "{}  {}  notebooks={}{}",
            u.user_id,
            u.account_label(),
            u.notebook_count,
            if u.must_change_password {
                "  (password reset pending)"
            } else {
                ""
            }
        );
    }
    Ok(())
}

fn reset_password(
    db: &ServerDb,
    user: &str,
    password: Option<String>,
    temporary: bool,
) -> Result<(), String> {
    match password {
        Some(pw) => {
            db.set_user_password(user, &pw, temporary)
                .map_err(|e| e.to_string())?;
            println!("Password updated. All sign-ins of this account were ended.");
        }
        None => {
            let out = db
                .reset_user_password_temporary(user)
                .map_err(|e| e.to_string())?;
            println!(
                "Temporary password for {}: {}",
                out.account_label(),
                out.temporary_password
            );
            println!(
                "Give it to the user over a trusted channel; they must replace it when signing in."
            );
        }
    }
    Ok(())
}

fn delete_user(db: &ServerDb, user: &str, permanent: bool) -> Result<(), String> {
    if permanent {
        let out = db
            .delete_user_permanently(user)
            .map_err(|e| e.to_string())?;
        println!(
            "Permanently deleted {} and {} notebook(s).",
            out.account_label(),
            out.deleted_notebooks
        );
    } else {
        let out = db.trash_user(user).map_err(|e| e.to_string())?;
        println!(
            "Moved {} ({} notebook(s)) to the Trash for {ACCOUNT_TRASH_RETENTION_DAYS} days. Restore with `restore-user {}`.",
            out.account_label(),
            out.notebook_count,
            out.user_id
        );
    }
    Ok(())
}

fn migrate(data_dir: &std::path::Path, dry_run: bool) -> Result<(), String> {
    let path = db_path_in(data_dir);
    let db = ServerDb::open_unmigrated(&path)
        .map_err(|e| drawcraft_server::format_db_open_error(&path, &e))?;
    let report = db.migrate(dry_run).map_err(|e| e.to_string())?;
    if report.steps.is_empty() {
        println!("Schema is up to date (version {}).", report.to_version);
    } else {
        let verb = if report.dry_run {
            "Would apply"
        } else {
            "Applied"
        };
        println!(
            "{verb} migration {} -> {}:",
            report.from_version, report.to_version
        );
        for step in report.steps {
            println!("  - {step}");
        }
    }
    Ok(())
}

fn run(cli: Cli) -> Result<(), String> {
    let data_dir = cli.data_dir;
    let Some(command) = cli.command else {
        return serve(data_dir, cli.serve);
    };
    match command {
        Command::Serve => serve(data_dir, cli.serve),
        Command::Migrate { dry_run } => migrate(&data_dir, dry_run),
        Command::Status => print_status(&open_db_in_dir(&data_dir)?),
        Command::Users { trash } => print_users(&open_db_in_dir(&data_dir)?, trash),
        Command::ResetPassword {
            user,
            password,
            temporary,
        } => reset_password(&open_db_in_dir(&data_dir)?, &user, password, temporary),
        Command::DeleteUser { user, permanent } => {
            delete_user(&open_db_in_dir(&data_dir)?, &user, permanent)
        }
        Command::RestoreUser { user } => {
            let out = open_db_in_dir(&data_dir)?
                .restore_trashed_user(&user)
                .map_err(|e| e.to_string())?;
            println!(
                "Restored {} with {} notebook(s).",
                out.account_label(),
                out.restored_notebooks
            );
            Ok(())
        }
        Command::CleanupTrash => {
            let n = open_db_in_dir(&data_dir)?
                .cleanup_expired_trashed_users()
                .map_err(|e| e.to_string())?;
            println!("Permanently deleted {n} expired account(s).");
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::new().filter_or("DRAWCRAFT_LOG", "info")).init();
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
