#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

pub mod engine;
pub mod metrics;
pub mod storage;
pub mod types;

#[cfg(feature = "chaos")]
pub mod chaos;

use tracing::{Level, event};

use crate::types::Accounts;

pub use engine::Engine;

pub fn write_accounts<W: std::io::Write>(
    accounts: &Accounts,
    writer: W,
) -> Result<(), Box<dyn std::error::Error>> {
    let count = accounts.len();
    event!(Level::INFO, count, "writing account summaries");

    let mut csv_writer = csv::Writer::from_writer(writer);
    for account in accounts.values() {
        csv_writer.serialize(account)?;
    }
    csv_writer.flush()?;

    event!(Level::INFO, count, "finished writing accounts");
    Ok(())
}

#[cfg(test)]
mod lib_tests;
