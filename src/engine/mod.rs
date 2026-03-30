pub mod actor;
pub mod dispatcher;
pub mod writer;

use anyhow::Result;
use tokio_util::sync::CancellationToken;
use tracing::{Level, event};

use crate::storage::{Database, queries, schema};
use crate::types::Accounts;

pub struct Engine {
    pub csv_path: String,
    pub db_path: String,
}

impl Engine {
    #[must_use]
    pub fn new(csv_path: String, db_path: String) -> Self {
        Self { csv_path, db_path }
    }

    pub async fn process(&self, cancel: CancellationToken) -> Result<Accounts> {
        let write_db = Database::open(&self.db_path)?;
        schema::init_schema(&write_db.conn)?;

        let checkpoint = queries::get_checkpoint(&write_db.conn)?;
        event!(Level::INFO, checkpoint, "loaded checkpoint");

        let existing_accounts = queries::get_all_accounts(&write_db.conn)?;
        event!(
            Level::INFO,
            count = existing_accounts.len(),
            "loaded existing accounts from DB"
        );

        let (writer_tx, writer_rx) = tokio::sync::mpsc::channel(1024);
        let writer_handle = tokio::spawn(writer::run_writer(write_db, writer_rx));

        let accounts = dispatcher::run_dispatcher(
            &self.csv_path,
            checkpoint,
            writer_tx,
            self.db_path.clone(),
            cancel,
            existing_accounts,
        )
        .await?;

        writer_handle
            .await
            .map_err(|e| anyhow::anyhow!("writer task panicked: {e}"))??;

        Ok(accounts)
    }
}
