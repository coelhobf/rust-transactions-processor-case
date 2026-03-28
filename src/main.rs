use std::env;
use std::process;

use rust_decimal::Decimal;
use tracing::{debug, error, info, warn};

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum TransactionType {
    Deposit,
    Withdrawal,
    Dispute,
    Resolve,
    Chargeback,
}

#[derive(Debug, serde::Deserialize)]
struct Transaction {
    #[serde(rename = "type")]
    transaction_type: TransactionType,
    #[serde(rename = "client")]
    client_id: u16,
    #[serde(rename = "tx")]
    transaction_id: u32,
    amount: Option<Decimal>,
}

#[derive(Debug, serde::Serialize)]
struct Account {
    client: u16,
    available: Decimal,
    held: Decimal,
    total: Decimal,
    locked: bool,
}

fn read_transactions(path: &str) -> Result<Vec<Transaction>, Box<dyn std::error::Error>> {
    info!(path, "reading transactions from CSV");

    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_path(path)?;

    let mut transactions = Vec::new();
    for (i, result) in reader.deserialize::<Transaction>().enumerate() {
        match result {
            Ok(tx) => {
                debug!(
                    row = i + 1,
                    tx_id = tx.transaction_id,
                    client = tx.client_id,
                    ?tx.transaction_type,
                    ?tx.amount,
                    "parsed transaction"
                );
                transactions.push(tx);
            }
            Err(err) => {
                warn!(row = i + 1, %err, "skipping invalid row");
            }
        }
    }

    info!(count = transactions.len(), "finished reading transactions");
    Ok(transactions)
}

fn write_accounts(accounts: &[Account]) -> Result<(), Box<dyn std::error::Error>> {
    info!(
        count = accounts.len(),
        "writing account summaries to stdout"
    );

    let mut writer = csv::Writer::from_writer(std::io::stdout());
    for account in accounts {
        debug!(
            client = account.client,
            %account.available,
            %account.held,
            %account.total,
            account.locked,
            "writing account"
        );
        writer.serialize(account)?;
    }
    writer.flush()?;

    info!("finished writing accounts");
    Ok(())
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let csv_path = env::args().nth(1).unwrap_or_else(|| {
        error!("no CSV path provided");
        eprintln!("Usage: transactions_processor <transactions.csv>");
        process::exit(1);
    });

    info!(path = %csv_path, "starting transactions processor");

    let transactions = read_transactions(&csv_path).unwrap_or_else(|e| {
        error!(path = %csv_path, %e, "failed to read transactions");
        process::exit(1);
    });

    let accounts: Vec<Account> = vec![];
    write_accounts(&accounts).unwrap_or_else(|e| {
        error!(%e, "failed to write accounts");
        process::exit(1);
    });

    info!("done");
}
