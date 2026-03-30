use std::env;
use std::path::PathBuf;
use std::process;

use tokio_util::sync::CancellationToken;
use tracing::{Level, event};

use transactions_processor::{Engine, write_accounts};

#[tokio::main]
async fn main() {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    if env::var("LOG_FORMAT").as_deref() == Ok("json") {
        tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .with_writer(std::io::stderr)
            .json()
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_env_filter(env_filter)
            .with_writer(std::io::stderr)
            .init();
    }

    let (csv_path, db_path, ephemeral) = parse_args();

    event!(Level::INFO, path = %csv_path, db = %db_path, ephemeral, "starting transactions processor");

    let snapshotter = transactions_processor::metrics::init_recorder();

    let cancel = CancellationToken::new();
    let cancel_signal = cancel.clone();

    let _metrics_handle =
        transactions_processor::metrics::spawn_flush_task(snapshotter, cancel.clone());

    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut sigterm =
                signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
            tokio::select! {
                biased;
                _ = sigterm.recv() => {
                    event!(Level::WARN, "received SIGTERM, shutting down gracefully");
                }
                result = tokio::signal::ctrl_c() => {
                    if result.is_ok() {
                        event!(Level::WARN, "received ctrl-c, shutting down gracefully");
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            if tokio::signal::ctrl_c().await.is_ok() {
                event!(Level::WARN, "received ctrl-c, shutting down gracefully");
            }
        }
        cancel_signal.cancel();
    });

    let engine = Engine::new(csv_path.clone(), db_path.clone());
    let accounts = engine.process(cancel).await.unwrap_or_else(|e| {
        event!(Level::ERROR, path = %csv_path, %e, "failed to process transactions");
        process::exit(1);
    });

    write_accounts(&accounts, std::io::stdout()).unwrap_or_else(|e| {
        event!(Level::ERROR, %e, "failed to write accounts");
        process::exit(1);
    });

    if ephemeral {
        cleanup_ephemeral_db(&db_path);
    }

    event!(Level::INFO, "done");
}

fn parse_args() -> (String, String, bool) {
    let csv_path = env::args().nth(1).unwrap_or_else(|| {
        eprintln!("Usage: transactions_processor <transactions.csv>");
        process::exit(1);
    });

    let (db_path, ephemeral) = match env::var("ENGINE_DB_PATH") {
        Ok(p) => (p, false),
        Err(_) => {
            let tmp = env::temp_dir().join(format!("engine_{}.db", process::id()));
            (tmp.to_string_lossy().to_string(), true)
        }
    };

    (csv_path, db_path, ephemeral)
}

fn cleanup_ephemeral_db(db_path: &str) {
    let base = PathBuf::from(db_path);
    for suffix in ["", "-wal", "-shm"] {
        let mut p = base.as_os_str().to_owned();
        p.push(suffix);
        let _ = std::fs::remove_file(p);
    }
}
