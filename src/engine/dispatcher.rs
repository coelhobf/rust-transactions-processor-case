use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::io::{BufRead, BufReader, Seek, SeekFrom};

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{Level, event};

use crate::engine::actor;
use crate::types::{Account, Accounts, ActorMessage, ClientId, Transaction, WriteCommand};

#[allow(clippy::too_many_lines)]
pub async fn run_dispatcher(
    csv_path: &str,
    checkpoint: u64,
    writer_tx: mpsc::Sender<WriteCommand>,
    db_path: String,
    cancel: CancellationToken,
    existing_accounts: Accounts,
) -> Result<Accounts> {
    let file = std::fs::File::open(csv_path)
        .with_context(|| format!("failed to open CSV file: {csv_path}"))?;
    let mut buf_reader = BufReader::new(file);

    let mut header_line = String::new();
    buf_reader
        .read_line(&mut header_line)
        .context("failed to read CSV header line")?;
    let header_byte_len = header_line.len() as u64;

    let headers = {
        let mut hdr_reader = csv::ReaderBuilder::new()
            .has_headers(false)
            .trim(csv::Trim::All)
            .from_reader(header_line.as_bytes());
        hdr_reader
            .records()
            .next()
            .ok_or_else(|| anyhow::anyhow!("CSV file has no header row"))??
    };

    let start_offset = if checkpoint > header_byte_len {
        buf_reader.seek(SeekFrom::Start(checkpoint))?;
        checkpoint
    } else {
        header_byte_len
    };

    let mut csv_reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .trim(csv::Trim::All)
        .flexible(true)
        .from_reader(buf_reader);

    let mut actors: HashMap<ClientId, mpsc::Sender<ActorMessage>> = HashMap::new();
    let mut actor_handles: Vec<JoinHandle<Account>> = Vec::new();
    let mut existing_accounts = existing_accounts;

    let mut record = csv::StringRecord::new();
    let mut i = 0usize;
    loop {
        if cancel.is_cancelled() {
            event!(Level::WARN, "dispatcher cancelled, stopping CSV read");
            break;
        }

        match csv_reader.read_record(&mut record) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => {
                event!(Level::WARN, row = i + 1, %e, "skipping invalid CSV row");
                metrics::counter!("transactions_failed_total", "reason" => "parse_error")
                    .increment(1);
                i += 1;
                continue;
            }
        }

        let tx: Transaction = match record.deserialize(Some(&headers)) {
            Ok(t) => t,
            Err(e) => {
                event!(Level::WARN, row = i + 1, %e, "skipping invalid transaction row");
                metrics::counter!("transactions_failed_total", "reason" => "parse_error")
                    .increment(1);
                i += 1;
                continue;
            }
        };

        event!(
            Level::DEBUG,
            row = i + 1,
            tx_id = tx.transaction_id,
            client = tx.client_id,
            tx_type = %tx.transaction_type,
            amount = %tx.amount,
            "dispatching transaction"
        );

        if let Entry::Vacant(e) = actors.entry(tx.client_id) {
            let (actor_tx, actor_rx) = mpsc::channel(512);
            let writer = writer_tx.clone();
            let path = db_path.clone();
            let client = tx.client_id;
            let initial_account = existing_accounts
                .remove(&client)
                .unwrap_or_else(|| Account::new(client));
            let handle = tokio::spawn(async move {
                actor::run_actor(client, initial_account, actor_rx, writer, path).await
            });
            actor_handles.push(handle);
            e.insert(actor_tx);
            metrics::counter!("accounts_created_total").increment(1);
        }

        let sender = actors.get(&tx.client_id).expect("actor just inserted");
        if let Err(e) = sender.send(ActorMessage::ProcessTransaction(tx)).await {
            event!(Level::ERROR, %e, "failed to send transaction to actor");
        }

        i += 1;
    }

    let final_offset = start_offset + csv_reader.position().byte();
    event!(
        Level::INFO,
        final_offset,
        "finished reading CSV, shutting down actors"
    );

    for (_, sender) in actors.drain() {
        let _ = sender.send(ActorMessage::Shutdown).await;
    }

    let mut accounts = existing_accounts;
    for handle in actor_handles {
        match handle.await {
            Ok(account) => {
                accounts.insert(account.client, account);
            }
            Err(e) => {
                event!(Level::ERROR, %e, "actor task panicked");
            }
        }
    }

    let _ = writer_tx
        .send(WriteCommand::FlushAndShutdown {
            byte_offset: final_offset,
        })
        .await;

    Ok(accounts)
}
