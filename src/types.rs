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

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransactionType {
    Deposit,
    Withdrawal,
    Dispute,
    Resolve,
    Chargeback,
}

type ClientId = u16;
type TransactionId = u32;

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

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Account {
    pub client: u16,
    pub available: Decimal,
    pub held: Decimal,
    pub total: Decimal,
    pub locked: bool,
}

impl Account {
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
