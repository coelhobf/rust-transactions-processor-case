use anyhow::Result;
use rusqlite::params;
use tokio::sync::mpsc;

use crate::storage::{Database, queries};
use crate::types::{ClientId, TransactionId, WriteCommand};

struct PendingInsert {
    tx_id: TransactionId,
    client_id: ClientId,
    tx_type: String,
    amount: String,
}

fn flush_insert_batch(
    conn: &mut rusqlite::Connection,
    batch: &mut Vec<PendingInsert>,
) -> Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    for row in batch.drain(..) {
        tx.execute(
            "INSERT OR IGNORE INTO transactions (tx_id, client_id, tx_type, amount)
             VALUES (?1, ?2, ?3, ?4)",
            params![row.tx_id, row.client_id, &row.tx_type, &row.amount],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub async fn run_writer(
    mut db: Database,
    mut rx: mpsc::Receiver<WriteCommand>,
) -> Result<()> {
    let mut batch: Vec<PendingInsert> = Vec::with_capacity(64);

    while let Some(cmd) = rx.recv().await {
        match cmd {
            WriteCommand::InsertTransaction {
                tx_id,
                client_id,
                tx_type,
                amount,
            } => {
                batch.push(PendingInsert {
                    tx_id,
                    client_id,
                    tx_type,
                    amount,
                });
                if batch.len() >= 64 {
                    flush_insert_batch(&mut db.conn, &mut batch)?;
                }
            }
            WriteCommand::UpsertAccount { account } => {
                flush_insert_batch(&mut db.conn, &mut batch)?;
                queries::upsert_account(&db.conn, &account)?;
            }
            WriteCommand::FlushAndShutdown { byte_offset } => {
                flush_insert_batch(&mut db.conn, &mut batch)?;
                queries::write_checkpoint(&db.conn, byte_offset)?;
                break;
            }
        }
    }

    Ok(())
}
