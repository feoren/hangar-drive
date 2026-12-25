//! Entry point and admin CLI: `hangar-drive-server <command>`, without a command it serves.
//! Configuration: environment variables (`config.rs`, `docs/self-hosting.md`).
//!
//! In Docker the commands run in the running container, for example
//! `docker compose exec server hangar-drive-server invite`. `gc` and `purge` delete data and
//! refuse while the server runs on the same data folder (finding L5); they run with the server
//! stopped: `docker compose run --rm server purge ...`.

use std::io::{BufRead, IsTerminal, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use hangar_drive_crypto::identity::server_key_number;
use hangar_drive_protocol::ids::{AccountId, CommitId, FolderId};
use hangar_drive_server::config::Config;
use hangar_drive_server::service::{accounts, admin, invites, retention};
use hangar_drive_server::{DataDirLock, Deps, StartError};
use tracing_subscriber::EnvFilter;

const USAGE: &str = "usage: hangar-drive-server [command]

  serve                              run the server (default)
  healthcheck                        exit 0 if the local server answers its health check
  invite [--days N] [--pin [--cert FILE | --spki SHA256-HEX]]
                                     create a single-use invite (default 7 days) and
                                     print its link; needs HANGAR_DRIVE_PUBLIC_URL;
                                     --pin adds the SPKI pin of a self-signed certificate
  server-key-number [--cert FILE | --spki SHA256-HEX]
                                     print the server key number devices compare
  status                             accounts, usage, pins and warnings
  pin list                           list anomaly pins
  pin lift ACCOUNT COMMIT            lift the pins on a commit
  purge account ACCOUNT [--yes]      delete an account and everything it holds
  purge folder ACCOUNT FOLDER [--yes]
                                     delete one folder with all its versions
  purge retained ACCOUNT [--yes]     delete every version that is not live now
  gc                                 run one garbage collection step now

gc and purge need the server stopped (they refuse while it runs on the data folder).";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let config = match Config::from_env() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("configuration: {error}");
            return ExitCode::from(2);
        }
    };
    let command = args.first().map(String::as_str).unwrap_or("serve");
    if command == "healthcheck" {
        return healthcheck(&config);
    }
    if matches!(command, "-h" | "--help" | "help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    init_logging(command == "serve");
    // Worker threads: one per CPU the container may use (tokio's default, which follows a CPU
    // quota), or TOKIO_WORKER_THREADS.
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(hangar_drive_server::MAX_BLOCKING_THREADS)
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("could not start the async runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(config, &args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(config: Config, args: &[String]) -> Result<()> {
    let command = args.first().map(String::as_str).unwrap_or("serve");
    let rest = args.get(1..).unwrap_or(&[]);
    match command {
        "serve" => serve(config).await,
        "invite" => invite(&config, rest).await,
        "server-key-number" => key_number(&config, rest).await,
        "status" => status(&config).await,
        "pin" => pin(&config, rest).await,
        "purge" => purge(&config, rest).await,
        "gc" => {
            let _lock = DataDirLock::acquire(&config.data_dir)?;
            let (app, _shutdown) = open(&config).await?;
            let outcome = retention::run_step(&app)
                .await
                .map_err(|e| anyhow!("{e}"))?;
            println!("{outcome:?}");
            Ok(())
        }
        other => bail!("unknown command {other:?}\n\n{USAGE}"),
    }
}

async fn open(
    config: &Config,
) -> Result<(
    hangar_drive_server::app::AppState,
    tokio::sync::watch::Sender<bool>,
)> {
    hangar_drive_server::open_app(
        config,
        Deps {
            gc_job: false,
            ..Deps::default()
        },
    )
    .await
    .map_err(|e: StartError| anyhow!("{e}"))
}

/// Connections waiting to be accepted, as `TcpListener::bind` sets it.
const BACKLOG: u32 = 1024;

/// The bound socket, not yet listening; with the options of `TcpListener::bind`.
fn bind(addr: SocketAddr) -> std::io::Result<tokio::net::TcpSocket> {
    let socket = if addr.is_ipv4() {
        tokio::net::TcpSocket::new_v4()?
    } else {
        tokio::net::TcpSocket::new_v6()?
    };
    // A restart right after a stop must not fail on connections in TIME_WAIT. On Windows the
    // option would let two servers share the port instead.
    #[cfg(not(windows))]
    socket.set_reuseaddr(true)?;
    socket.bind(addr)?;
    Ok(socket)
}

async fn serve(config: Config) -> Result<()> {
    let addr = config.bind_addr();
    // Bound first, so a taken port ends the start before the intake log is touched; listening
    // only once the server is built, so nobody connects while the log is still written again.
    let listening = || format!("listening on {addr}");
    let socket = bind(addr).with_context(listening)?;
    let server = hangar_drive_server::build(&config, Deps::default())
        .await
        .map_err(|e| anyhow!("{e}"))?;
    let listener = socket.listen(BACKLOG).with_context(listening)?;
    let l = config.limits;
    let free = server.app.disk.available();
    tracing::info!(
        %addr,
        tls = server.is_tls(),
        data_dir = %config.data_dir.display(),
        version = hangar_drive_server::VERSION,
        protocol = hangar_drive_protocol::PROTOCOL_VERSION,
        retention_days = l.retention_ms / 86_400_000,
        min_commits = l.min_commits,
        quota = l.quota,
        headroom = l.headroom,
        account_budget = l.account_budget,
        device_budget = l.device_budget,
        disk_reserve = l.disk_reserve,
        pending_upload_days = l.pending_max_ms / 86_400_000,
        uploads_per_minute = config.uploads_per_minute,
        trusted_proxies = %trusted_list(&config),
        public_url = config.public_url.as_deref().unwrap_or_default(),
        min_client_version = %config
            .min_client_version
            .map_or_else(|| "none".to_owned(), |v| v.to_string()),
        "server ready"
    );
    // Uncommitted chunks of one file stay at most M days, and the device budget caps what a
    // device stores per day (ADR 0001, amendment "uploads longer than a day").
    if l.largest_upload() < l.quota {
        tracing::warn!(
            largest_upload = l.largest_upload(),
            quota = l.quota,
            device_budget = l.device_budget,
            pending_upload_days = l.pending_max_ms / 86_400_000,
            "operator warning: a single file larger than HANGAR_DRIVE_PENDING_UPLOAD_DAYS times \
             the device budget can never finish its upload; raise either to allow files up to \
             the quota"
        );
    }
    // What the operator of a host without a terminal (a NAS) would otherwise ask `status` for.
    match accounts::count(&server.app.db).await {
        Ok(count) => tracing::info!(
            accounts = count,
            disk_free = free.map_or_else(|| "unknown".to_owned(), mib),
            "data"
        ),
        Err(error) => tracing::warn!(%error, "could not count the accounts"),
    }
    if free.is_some_and(|f| f < l.disk_reserve) {
        tracing::warn!(
            "operator warning: the disk is below its free reserve (HANGAR_DRIVE_DISK_RESERVE); \
             uploads are refused until space is freed"
        );
    }
    if hangar_drive_server::service::usage::entries_short(&server.app) {
        tracing::warn!(
            "operator warning: the file system is almost out of file entries (inodes); uploads \
             are refused until files are removed or the data folder moves"
        );
    }
    tokio::spawn(invites::run_job(
        server.app.clone(),
        config.data_dir.clone(),
    ));
    hangar_drive_server::serve(server, listener, shutdown_signal()).await?;
    tracing::info!("stopped");
    Ok(())
}

/// The trusted proxies as configured, or `none`.
fn trusted_list(config: &Config) -> String {
    if config.trusted_proxies.is_empty() {
        return "none".to_owned();
    }
    config
        .trusted_proxies
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

async fn invite(config: &Config, args: &[String]) -> Result<()> {
    let days = match flag(args, "--days") {
        None => 7,
        Some(d) => d
            .parse::<u32>()
            .ok()
            .filter(|d| (1..=accounts::MAX_INVITE_DAYS).contains(d))
            .ok_or_else(|| anyhow!("--days must be 1 to {}", accounts::MAX_INVITE_DAYS))?,
    };
    // Checked before the invite exists, so a missing address never leaves an unusable invite.
    let public_url = config.public_url.as_deref().ok_or_else(|| {
        anyhow!(
            "set {} to the address devices reach this server under, for example \
             https://drive.example.org/",
            hangar_drive_server::config::PUBLIC_URL_VAR
        )
    })?;
    // Only a self-signed setup needs a pin; a certificate from a public CA must not be pinned,
    // or its next renewal with a new key would lock every device out (ADR 0001, section 6).
    let pin = if args.iter().any(|a| a == "--pin") {
        Some(spki_pin(config, args)?)
    } else {
        if flag(args, "--cert").is_some() || flag(args, "--spki").is_some() {
            bail!("--cert and --spki only go with --pin");
        }
        None
    };
    let (app, _shutdown) = open(config).await?;
    let (token, expires_ms) = accounts::create_invite(&app.db, app.now_ms(), days).await?;
    eprintln!(
        "Single-use invite, valid for {days} days (until {} UTC). It is shown only now; send \
         the whole link, the part after # is the invite.",
        format_ms(expires_ms)
    );
    println!(
        "{}",
        hangar_drive_server::links::invite_link(public_url, &token, &app.server_id, pin.as_ref())
    );
    Ok(())
}

/// The SPKI pin from `--spki HEX`, `--cert FILE` or the configured TLS certificate.
fn spki_pin(config: &Config, args: &[String]) -> Result<[u8; 32]> {
    if let Some(hex) = flag(args, "--spki") {
        let bytes = decode_hex(hex).ok_or_else(|| {
            anyhow!("--spki takes the SHA-256 of the SubjectPublicKeyInfo as 64 hex digits")
        })?;
        return bytes
            .try_into()
            .map_err(|_| anyhow!("--spki takes 32 bytes (64 hex digits)"));
    }
    let path = match flag(args, "--cert") {
        Some(p) => std::path::PathBuf::from(p),
        None => config.tls.as_ref().map(|t| t.cert.clone()).ok_or_else(|| {
            anyhow!("give --cert FILE or --spki HEX, or set HANGAR_DRIVE_TLS_CERT")
        })?,
    };
    Ok(hangar_drive_server::tls::spki_pin_of_file(&path)?)
}

async fn key_number(config: &Config, args: &[String]) -> Result<()> {
    let pin = spki_pin(config, args)?;
    let (app, _shutdown) = open(config).await?;
    let number = server_key_number(&app.server_id, &pin);
    eprintln!(
        "Server key number of server {} (compare it with the number the device shows):",
        app.server_id
    );
    println!("{number}");
    Ok(())
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

fn format_ms(ms: u64) -> String {
    let secs = ms / 1000;
    let days = secs / 86_400;
    let (y, m, d) = civil_from_days(i64::try_from(days).unwrap_or(0));
    let rem = secs % 86_400;
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60
    )
}

/// Days since 1970-01-01 to a calendar date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let m = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1u64 << 20) as f64)
}

async fn status(config: &Config) -> Result<()> {
    let (app, _shutdown) = open(config).await?;
    let status = admin::status(&app).await.map_err(|e| anyhow!("{e}"))?;
    println!(
        "server {}  version {}",
        app.server_id,
        hangar_drive_server::VERSION
    );
    match status.disk_available {
        Some(free) => println!(
            "disk: {} free, reserve {}",
            mib(free),
            mib(status.disk_reserve)
        ),
        None => println!("disk: free space unknown on this platform"),
    }
    println!("open invites: {}", status.open_invites);
    println!("accounts: {}", status.accounts.len());
    for a in &status.accounts {
        println!(
            "{}\tdevices {}\tfolders {} ({} retired)\tlive {}\tstored {}\tpins {}\t{}",
            a.id,
            a.devices,
            a.folders,
            a.retired_folders,
            mib(a.live_bytes),
            mib(a.stored_bytes),
            a.pins,
            if a.warnings.is_empty() {
                "ok".to_owned()
            } else {
                a.warnings.join(", ")
            }
        );
    }
    Ok(())
}

async fn pin(config: &Config, args: &[String]) -> Result<()> {
    let (app, _shutdown) = open(config).await?;
    match args.first().map(String::as_str) {
        Some("list") => {
            for p in admin::pins(&app).await.map_err(|e| anyhow!("{e}"))? {
                println!(
                    "{}\t{}\t{}\tcreated {}\tuntil {}{}",
                    p.account,
                    p.folder,
                    p.commit,
                    format_ms(p.created_ms),
                    format_ms(p.until_ms),
                    if p.lapsed { "\tlapsed" } else { "" }
                );
            }
            Ok(())
        }
        Some("lift") => {
            let account = parse_account(args.get(1))?;
            let commit = args
                .get(2)
                .and_then(|c| CommitId::from_hex(c).ok())
                .ok_or_else(|| anyhow!("usage: pin lift ACCOUNT COMMIT"))?;
            let lifted = admin::lift_pin(&app, &account, &commit)
                .await
                .map_err(|e| anyhow!("{e}"))?;
            if lifted == 0 {
                bail!("no pin on that commit");
            }
            eprintln!("lifted {lifted} pin(s); the next garbage collection step frees what only they held");
            Ok(())
        }
        _ => bail!("usage: pin list | pin lift ACCOUNT COMMIT"),
    }
}

fn parse_account(arg: Option<&String>) -> Result<AccountId> {
    arg.and_then(|a| AccountId::from_hex(a).ok())
        .ok_or_else(|| anyhow!("ACCOUNT is the account ID in hex (see status)"))
}

/// What the operator types to confirm a purge: the ID of what goes. A folder purge asks for
/// the folder ID (finding L6), so an account ID copied from `status` cannot confirm the
/// deletion of a folder the operator did not look at.
fn confirmation_for(
    kind: &str,
    account: &AccountId,
    folder: Option<&FolderId>,
) -> (&'static str, String) {
    match (kind, folder) {
        ("folder", Some(folder)) => ("folder ID", folder.to_hex()),
        _ => ("account ID", account.to_hex()),
    }
}

/// Asks the operator to type `expected` (named `label`), unless `--yes` was given.
fn confirm(args: &[String], what: &str, label: &str, expected: &str) -> Result<()> {
    if args.iter().any(|a| a == "--yes") {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        bail!("refusing to {what} without a terminal; add --yes to confirm");
    }
    eprint!("This will {what} at once and cannot be undone. Type the {label} to confirm: ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    confirmed(&line, expected)
}

fn confirmed(line: &str, expected: &str) -> Result<()> {
    if line.trim() != expected {
        bail!("not confirmed");
    }
    Ok(())
}

async fn purge(config: &Config, args: &[String]) -> Result<()> {
    let kind = args.first().map(String::as_str);
    let account = parse_account(args.get(1))?;
    let _lock = DataDirLock::acquire(&config.data_dir)?;
    let (app, _shutdown) = open(config).await?;
    match kind {
        Some("account") => {
            let (label, expected) = confirmation_for("account", &account, None);
            confirm(
                args,
                "delete the account and everything it holds",
                label,
                &expected,
            )?;
            admin::purge_account(&app, &account)
                .await
                .map_err(|e| anyhow!("{e}"))?;
            eprintln!("account deleted");
        }
        Some("folder") => {
            let folder = args
                .get(2)
                .and_then(|f| FolderId::from_hex(f).ok())
                .ok_or_else(|| anyhow!("usage: purge folder ACCOUNT FOLDER"))?;
            let (label, expected) = confirmation_for("folder", &account, Some(&folder));
            confirm(
                args,
                "delete the folder with all its versions",
                label,
                &expected,
            )?;
            admin::purge_folder(&app, &account, &folder)
                .await
                .map_err(|e| anyhow!("{e}"))?;
            eprintln!("folder deleted");
        }
        Some("retained") => {
            let (label, expected) = confirmation_for("retained", &account, None);
            confirm(
                args,
                "delete every version that is not live",
                label,
                &expected,
            )?;
            let outcome = admin::purge_retained(&app, &account)
                .await
                .map_err(|e| anyhow!("{e}"))?;
            eprintln!(
                "deleted {} objects ({}) and {} commit bodies",
                outcome.deleted_objects,
                mib(outcome.deleted_bytes),
                outcome.deleted_side_commits
            );
        }
        _ => bail!("usage: purge account|folder|retained ACCOUNT [FOLDER] [--yes]"),
    }
    Ok(())
}

/// Completes on Ctrl+C or, on Unix, on SIGTERM (what `docker stop` sends).
async fn shutdown_signal() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => tracing::info!("Ctrl+C received, shutting down"),
        () = terminate => tracing::info!("SIGTERM received, shutting down"),
    }
}

/// With TLS in the server the probe cannot speak plain HTTP to it; then an accepted TCP
/// connection counts as healthy.
fn healthcheck(config: &Config) -> ExitCode {
    // The address the server listens on; an unspecified one (every interface) is reached over
    // loopback of its family.
    let ip = match config.bind {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    let addr = SocketAddr::new(ip, config.port);
    let timeout = Duration::from_secs(3);
    let ok = if config.tls.is_some() {
        std::net::TcpStream::connect_timeout(&addr, timeout).is_ok()
    } else {
        matches!(
            hangar_drive_server::probe::health_ok(addr, timeout),
            Ok(true)
        )
    };
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Log level from `RUST_LOG`; `info` for the server, `warn` for CLI commands, whose output is
/// for the operator.
fn init_logging(serving: bool) {
    let default = if serving { "info,sqlx=warn" } else { "warn" };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_hex() {
        assert_eq!(format_ms(0), "1970-01-01 00:00");
        assert_eq!(format_ms(1_767_225_600_000), "2026-01-01 00:00");
        assert_eq!(decode_hex("00ff"), Some(vec![0, 255]));
        assert_eq!(decode_hex("0"), None);
    }

    #[test]
    fn a_folder_purge_is_confirmed_with_the_folder_id() {
        let account = AccountId::from_bytes([1; 16]);
        let folder = FolderId::from_bytes([2; 16]);
        let (label, expected) = confirmation_for("folder", &account, Some(&folder));
        assert_eq!(
            (label, expected.as_str()),
            ("folder ID", folder.to_hex().as_str())
        );
        assert!(confirmed(&format!("{}\n", folder.to_hex()), &expected).is_ok());
        assert!(
            confirmed(&account.to_hex(), &expected).is_err(),
            "the account ID does not confirm a folder purge"
        );
        let (label, expected) = confirmation_for("account", &account, None);
        assert_eq!((label, expected), ("account ID", account.to_hex()));
    }
}
