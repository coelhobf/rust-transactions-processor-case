use anyhow::Result;
use rusqlite::params;
use tokio::sync::mpsc;

use crate::storage::{Database, queries};
use crate::types::{Account, ClientId, Disputed, TransactionId, WriteCommand};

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
    let mut pending_actors: Vec<(Account, Disputed)> = Vec::new();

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
            WriteCommand::UpsertAccount { account, disputed } => {
                pending_actors.push((account, disputed));
            }
            WriteCommand::FlushAndShutdown { byte_offset } => {
                flush_insert_batch(&mut db.conn, &mut batch)?;

                let tx = db.conn.transaction()?;
                for (account, disputed) in &pending_actors {
                    queries::upsert_account(&tx, account)?;
                    tx.execute(
                        "DELETE FROM disputes WHERE client_id = ?1",
                        params![u32::from(account.client)],
                    )?;
                    for &tx_id in disputed {
                        tx.execute(
                            "INSERT INTO disputes (client_id, tx_id) VALUES (?1, ?2)",
                            params![u32::from(account.client), tx_id],
                        )?;
                    }
                }
                queries::write_checkpoint(&tx, byte_offset)?;
                tx.commit()?;

                break;
            }
        }
    }

    Ok(())
}
