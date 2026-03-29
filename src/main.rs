use std::env;
use std::process;

use rust_decimal::Decimal;
use tracing::{Level, event};

mod types;
use crate::types::TransactionType;
use crate::types::{Account, Accounts, Disputed, Transaction, Transactions};

fn find_original_amount(transactions: &Transactions, tx: &Transaction) -> Option<Decimal> {
    match transactions.get(&tx.transaction_id) {
        Some(original) if original.client_id == tx.client_id => Some(original.amount),
        Some(_) => {
            event!(
                Level::ERROR,
                tx_id = tx.transaction_id,
                client = tx.client_id,
                "transaction does not belong to this client"
            );
            None
        }
        None => {
            event!(
                Level::ERROR,
                tx_id = tx.transaction_id,
                "referenced transaction does not exist"
            );
            None
        }
    }
}

fn process_transaction(
    accounts: &mut Accounts,
    transactions: &mut Transactions,
    disputed: &mut Disputed,
    tx: &Transaction,
) {
    let account = accounts
        .entry(tx.client_id)
        .or_insert_with(|| Account::new(tx.client_id));

    if account.locked {
        event!(
            Level::ERROR,
            client = tx.client_id,
            "trying to modify a locked account"
        );
        return;
    }

    match tx.transaction_type {
        TransactionType::Deposit => {
            account.available += tx.amount;
            account.update_total();
            transactions.insert(tx.transaction_id, tx.clone());
        }
        TransactionType::Withdrawal => {
            if account.available >= tx.amount {
                account.available -= tx.amount;
                account.update_total();
                transactions.insert(tx.transaction_id, tx.clone());
            } else {
                event!(
                    Level::ERROR,
                    tx_id = tx.transaction_id,
                    "insufficient funds for withdrawal"
                );
            }
        }
        TransactionType::Dispute => {
            if disputed.contains(&tx.transaction_id) {
                event!(
                    Level::ERROR,
                    tx_id = tx.transaction_id,
                    "transaction is already under dispute"
                );
                return;
            }
            let Some(amount) = find_original_amount(transactions, tx) else {
                return;
            };
            if account.available >= amount {
                account.available -= amount;
                account.held += amount;
                account.update_total();
                disputed.insert(tx.transaction_id);
            } else {
                event!(
                    Level::ERROR,
                    tx_id = tx.transaction_id,
                    "insufficient available funds to dispute"
                );
            }
        }
        TransactionType::Resolve => {
            if !disputed.contains(&tx.transaction_id) {
                event!(
                    Level::ERROR,
                    tx_id = tx.transaction_id,
                    "transaction is not under dispute"
                );
                return;
            }
            let Some(amount) = find_original_amount(transactions, tx) else {
                return;
            };
            if account.held >= amount {
                account.held -= amount;
                account.available += amount;
                account.update_total();
                disputed.remove(&tx.transaction_id);
            } else {
                event!(
                    Level::ERROR,
                    tx_id = tx.transaction_id,
                    "insufficient held funds to resolve"
                );
            }
        }
        TransactionType::Chargeback => {
            if !disputed.contains(&tx.transaction_id) {
                event!(
                    Level::ERROR,
                    tx_id = tx.transaction_id,
                    "transaction is not under dispute"
                );
                return;
            }
            let Some(amount) = find_original_amount(transactions, tx) else {
                return;
            };
            if account.held >= amount {
                account.held -= amount;
                account.update_total();
            }
            disputed.remove(&tx.transaction_id);
            account.locked = true;
        }
    }
}

fn read_transactions(path: &str) -> Result<Vec<Transaction>, Box<dyn std::error::Error>> {
    event!(Level::INFO, path, "reading transactions from CSV");

    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_path(path)?;

    let mut transactions = Vec::new();
    for (i, result) in reader.deserialize::<Transaction>().enumerate() {
        match result {
            Ok(tx) => {
                event!(Level::DEBUG,
                    row = i + 1,
                    tx_id = tx.transaction_id,
                    client = tx.client_id,
                    ?tx.transaction_type,
                    %tx.amount,
                    "parsed transaction"
                );
                transactions.push(tx);
            }
            Err(err) => {
                event!(Level::WARN, row = i + 1, %err, "skipping invalid row");
            }
        }
    }

    event!(
        Level::INFO,
        count = transactions.len(),
        "finished reading transactions"
    );
    Ok(transactions)
}

fn write_accounts(accounts: &Accounts) -> Result<(), Box<dyn std::error::Error>> {
    event!(
        Level::INFO,
        count = accounts.len(),
        "writing account summaries to stdout"
    );

    let mut writer = csv::Writer::from_writer(std::io::stdout());
    for account in accounts.values() {
        event!(Level::DEBUG,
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

    event!(Level::INFO, "finished writing accounts");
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
        event!(Level::ERROR, "no CSV path provided");
        eprintln!("Usage: transactions_processor <transactions.csv>");
        process::exit(1);
    });

    event!(Level::INFO, path = %csv_path, "starting transactions processor");

    let transactions = read_transactions(&csv_path).unwrap_or_else(|e| {
        event!(Level::ERROR, path = %csv_path, %e, "failed to read transactions");
        process::exit(1);
    });

    let mut accounts: Accounts = Accounts::new();
    let mut tx_map: Transactions = Transactions::new();
    let mut disputed: Disputed = Disputed::new();
    for tx in &transactions {
        process_transaction(&mut accounts, &mut tx_map, &mut disputed, tx);
    }

    write_accounts(&accounts).unwrap_or_else(|e| {
        event!(Level::ERROR, %e, "failed to write accounts");
        process::exit(1);
    });

    event!(Level::INFO, "done");
}
