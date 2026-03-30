use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use rust_decimal::Decimal;
use tokio::sync::mpsc;
use tracing::{Level, event};

use crate::storage::queries;
use crate::types::{
    Account, ActorMessage, ClientId, EngineError, Transaction, TransactionId, TransactionType,
    WriteCommand,
};

pub(crate) fn lookup_original_amount(
    local_txs: &HashMap<TransactionId, Decimal>,
    read_conn: Option<&rusqlite::Connection>,
    tx_id: TransactionId,
    client_id: ClientId,
) -> Result<Decimal, EngineError> {
    if let Some(&amount) = local_txs.get(&tx_id) {
        return Ok(amount);
    }

    let conn = read_conn.ok_or(EngineError::UnknownTransaction(tx_id))?;
    let result = queries::get_tx_by_id(conn, tx_id)
        .map_err(|_| EngineError::UnknownTransaction(tx_id))?;

    match result {
        Some((stored_client_id, _tx_type, amount_str)) => {
            if stored_client_id != client_id {
                return Err(EngineError::ClientMismatch(tx_id));
            }
            Decimal::from_str(&amount_str).map_err(|_| EngineError::UnknownTransaction(tx_id))
        }
        None => Err(EngineError::UnknownTransaction(tx_id)),
    }
}

#[allow(clippy::too_many_lines)]
pub(crate) fn process_actor_transaction(
    account: &mut Account,
    disputed: &mut HashSet<TransactionId>,
    local_txs: &mut HashMap<TransactionId, Decimal>,
    tx: &Transaction,
    read_conn: Option<&rusqlite::Connection>,
) -> Result<Option<WriteCommand>, EngineError> {
    if account.locked {
        event!(Level::WARN, client = tx.client_id, "account is locked, skipping");
        metrics::counter!("transactions_failed_total", "reason" => "account_locked")
            .increment(1);
        return Err(EngineError::AccountLocked);
    }

    match tx.transaction_type {
        TransactionType::Deposit => {
            account.available += tx.amount;
            account.update_total();
            local_txs.insert(tx.transaction_id, tx.amount);
            metrics::counter!("transactions_processed_total", "type" => "deposit")
                .increment(1);
            Ok(Some(WriteCommand::InsertTransaction {
                tx_id: tx.transaction_id,
                client_id: tx.client_id,
                tx_type: tx.transaction_type.to_string(),
                amount: tx.amount.to_string(),
            }))
        }
        TransactionType::Withdrawal => {
            if account.available < tx.amount {
                event!(
                    Level::WARN,
                    tx_id = tx.transaction_id,
                    "insufficient funds for withdrawal"
                );
                metrics::counter!("transactions_failed_total", "reason" => "insufficient_funds")
                    .increment(1);
                return Err(EngineError::InsufficientFunds);
            }
            account.available -= tx.amount;
            account.update_total();
            local_txs.insert(tx.transaction_id, tx.amount);
            metrics::counter!("transactions_processed_total", "type" => "withdrawal")
                .increment(1);
            Ok(Some(WriteCommand::InsertTransaction {
                tx_id: tx.transaction_id,
                client_id: tx.client_id,
                tx_type: tx.transaction_type.to_string(),
                amount: tx.amount.to_string(),
            }))
        }
        TransactionType::Dispute => {
            if disputed.contains(&tx.transaction_id) {
                event!(
                    Level::WARN,
                    tx_id = tx.transaction_id,
                    "transaction already under dispute"
                );
                metrics::counter!("transactions_failed_total", "reason" => "duplicate_dispute")
                    .increment(1);
                return Err(EngineError::DuplicateDispute(tx.transaction_id));
            }
            let amount =
                lookup_original_amount(local_txs, read_conn, tx.transaction_id, tx.client_id)?;
            if account.available < amount {
                event!(
                    Level::WARN,
                    tx_id = tx.transaction_id,
                    "insufficient available funds to dispute"
                );
                metrics::counter!("transactions_failed_total", "reason" => "insufficient_funds")
                    .increment(1);
                return Err(EngineError::InsufficientFunds);
            }
            account.available -= amount;
            account.held += amount;
            account.update_total();
            disputed.insert(tx.transaction_id);
            metrics::counter!("disputes_opened_total").increment(1);
            Ok(None)
        }
        TransactionType::Resolve => {
            if !disputed.contains(&tx.transaction_id) {
                event!(
                    Level::WARN,
                    tx_id = tx.transaction_id,
                    "transaction not under dispute"
                );
                metrics::counter!("transactions_failed_total", "reason" => "not_disputed")
                    .increment(1);
                return Err(EngineError::TransactionNotDisputed(tx.transaction_id));
            }
            let amount =
                lookup_original_amount(local_txs, read_conn, tx.transaction_id, tx.client_id)?;
            if account.held < amount {
                event!(
                    Level::WARN,
                    tx_id = tx.transaction_id,
                    "insufficient held funds to resolve"
                );
                metrics::counter!("transactions_failed_total", "reason" => "insufficient_funds")
                    .increment(1);
                return Err(EngineError::InsufficientFunds);
            }
            account.held -= amount;
            account.available += amount;
            account.update_total();
            disputed.remove(&tx.transaction_id);
            metrics::counter!("disputes_resolved_total").increment(1);
            Ok(None)
        }
        TransactionType::Chargeback => {
            if !disputed.contains(&tx.transaction_id) {
                event!(
                    Level::WARN,
                    tx_id = tx.transaction_id,
                    "transaction not under dispute"
                );
                metrics::counter!("transactions_failed_total", "reason" => "not_disputed")
                    .increment(1);
                return Err(EngineError::TransactionNotDisputed(tx.transaction_id));
            }
            let amount =
                lookup_original_amount(local_txs, read_conn, tx.transaction_id, tx.client_id)?;
            if account.held >= amount {
                account.held -= amount;
                account.update_total();
            }
            disputed.remove(&tx.transaction_id);
            account.locked = true;
            metrics::counter!("chargebacks_total").increment(1);
            metrics::counter!("accounts_locked_total").increment(1);
            Ok(None)
        }
    }
}

pub async fn run_actor(
    client_id: ClientId,
    mut account: Account,
    mut rx: mpsc::Receiver<ActorMessage>,
    writer_tx: mpsc::Sender<WriteCommand>,
    db_path: String,
) -> Account {
    let read_conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok();

    let mut disputed: HashSet<TransactionId> = read_conn
        .as_ref()
        .and_then(|conn| crate::storage::queries::get_disputes(conn, client_id).ok())
        .unwrap_or_default();
    let mut local_txs: HashMap<TransactionId, Decimal> = HashMap::new();

    event!(Level::DEBUG, client_id, "actor started");

    while let Some(msg) = rx.recv().await {
        match msg {
            ActorMessage::ProcessTransaction(tx) => {
                if let Ok(Some(cmd)) = process_actor_transaction(
                    &mut account,
                    &mut disputed,
                    &mut local_txs,
                    &tx,
                    read_conn.as_ref(),
                ) {
                    let _ = writer_tx.send(cmd).await;
                }
            }
            ActorMessage::Shutdown => {
                let _ = writer_tx
                    .send(WriteCommand::UpsertAccount {
                        account: account.clone(),
                        disputed: disputed.clone(),
                    })
                    .await;
                break;
            }
        }
    }

    account
}
