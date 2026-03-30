use std::collections::{HashMap, HashSet};

use rust_decimal::Decimal;
use serde::{Deserialize, Deserializer};

fn decimal_non_negative<'de, D: Deserializer<'de>>(d: D) -> Result<Decimal, D::Error> {
    let s: String = Deserialize::deserialize(d)?;
    if s.is_empty() {
        return Ok(Decimal::ZERO);
    }
    let value: Decimal = s.parse().map_err(serde::de::Error::custom)?;
    if value < Decimal::ZERO {
        return Err(serde::de::Error::custom("amount must be >= 0"));
    }
    Ok(value)
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransactionType {
    Deposit,
    Withdrawal,
    Dispute,
    Resolve,
    Chargeback,
}

impl std::fmt::Display for TransactionType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Deposit => write!(f, "deposit"),
            Self::Withdrawal => write!(f, "withdrawal"),
            Self::Dispute => write!(f, "dispute"),
            Self::Resolve => write!(f, "resolve"),
            Self::Chargeback => write!(f, "chargeback"),
        }
    }
}

/// Widened from the spec's `u16` to `u32` to support the chaos test harness's
/// client lifecycle model, which can simulate millions of unique clients over
/// a single run.  The engine is width-agnostic (routes by value, not by range),
/// so any valid `u16` CSV still parses correctly.
pub type ClientId = u32;
pub type TransactionId = u32;

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Transaction {
    #[serde(rename = "type")]
    pub transaction_type: TransactionType,
    #[serde(rename = "client")]
    pub client_id: ClientId,
    #[serde(rename = "tx")]
    pub transaction_id: TransactionId,
    #[serde(deserialize_with = "decimal_non_negative")]
    pub amount: Decimal,
}

impl Transaction {
    #[must_use]
    pub fn new(
        transaction_type: TransactionType,
        client_id: ClientId,
        transaction_id: TransactionId,
        amount: Decimal,
    ) -> Self {
        Self {
            transaction_type,
            client_id,
            transaction_id,
            amount,
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Account {
    pub client: ClientId,
    pub available: Decimal,
    pub held: Decimal,
    pub total: Decimal,
    pub locked: bool,
}

impl Account {
    #[must_use]
    pub fn new(client_id: ClientId) -> Self {
        Self {
            client: client_id,
            available: Decimal::ZERO,
            held: Decimal::ZERO,
            total: Decimal::ZERO,
            locked: false,
        }
    }

    pub fn update_total(&mut self) {
        self.total = self.available + self.held;
    }
}

pub type Accounts = HashMap<ClientId, Account>;
pub type Transactions = HashMap<TransactionId, Transaction>;
pub type Disputed = HashSet<TransactionId>;

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum EngineError {
    #[error("insufficient funds")]
    InsufficientFunds,
    #[error("account is locked")]
    AccountLocked,
    #[error("unknown transaction {0}")]
    UnknownTransaction(TransactionId),
    #[error("transaction {0} is not under dispute")]
    TransactionNotDisputed(TransactionId),
    #[error("transaction {0} is already under dispute")]
    DuplicateDispute(TransactionId),
    #[error("client mismatch for transaction {0}")]
    ClientMismatch(TransactionId),
}

pub enum WriteCommand {
    InsertTransaction {
        tx_id: TransactionId,
        client_id: ClientId,
        tx_type: String,
        amount: String,
    },
    UpsertAccount {
        account: Account,
        disputed: Disputed,
    },
    FlushAndShutdown {
        byte_offset: u64,
    },
}

pub enum ActorMessage {
    ProcessTransaction(Transaction),
    Shutdown,
}
