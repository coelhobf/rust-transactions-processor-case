use std::env;
use std::process;
use tracing::{Level, event};

use transactions_processor::{process_csv, write_accounts};

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let csv_path = env::args().nth(1).unwrap_or_else(|| {
        event!(Level::ERROR, "no CSV path provided");
        eprintln!("Usage: transactions_processor <transactions.csv>");
        process::exit(1);
    });

    event!(Level::INFO, path = %csv_path, "starting transactions processor");

    let accounts = process_csv(&csv_path).unwrap_or_else(|e| {
        event!(Level::ERROR, path = %csv_path, %e, "failed to process transactions");
        process::exit(1);
    });

    write_accounts(&accounts, std::io::stdout()).unwrap_or_else(|e| {
        event!(Level::ERROR, %e, "failed to write accounts");
        process::exit(1);
    });

    event!(Level::INFO, "done");
}
