use std::str::FromStr;

use anyhow::Result;
use rust_decimal::Decimal;
use rusqlite::{Connection, params};

use crate::types::{Account, Accounts, ClientId, Disputed, TransactionId};

pub fn insert_tx(
    conn: &Connection,
    tx_id: TransactionId,
    client_id: ClientId,
    tx_type: &str,
    amount: &str,
) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO transactions (tx_id, client_id, tx_type, amount)
         VALUES (?1, ?2, ?3, ?4)",
        params![tx_id, client_id, tx_type, amount],
    )?;
    Ok(())
}

pub fn get_tx_by_id(
    conn: &Connection,
    tx_id: TransactionId,
) -> Result<Option<(ClientId, String, String)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT client_id, tx_type, amount FROM transactions WHERE tx_id = ?1",
    )?;
    let result = stmt.query_row(params![tx_id], |row| {
        Ok((
            row.get::<_, u16>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    });
    match result {
        Ok(row) => Ok(Some(row)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn upsert_account(conn: &Connection, account: &Account) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO accounts (client_id, available, held, total, locked)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            u32::from(account.client),
            account.available.to_string(),
            account.held.to_string(),
            account.total.to_string(),
            i32::from(account.locked),
        ],
    )?;
    Ok(())
}

pub fn write_checkpoint(conn: &Connection, byte_offset: u64) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO checkpoint (id, last_byte_offset) VALUES (1, ?1)",
        params![byte_offset.cast_signed()],
    )?;
    Ok(())
}

pub fn get_checkpoint(conn: &Connection) -> Result<u64> {
    let offset: i64 = conn
        .query_row(
            "SELECT last_byte_offset FROM checkpoint WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);
    Ok(offset.cast_unsigned())
}

pub fn get_disputes(conn: &Connection, client_id: ClientId) -> Result<Disputed> {
    let mut stmt =
        conn.prepare_cached("SELECT tx_id FROM disputes WHERE client_id = ?1")?;
    let rows = stmt.query_map(params![u32::from(client_id)], |row| {
        row.get::<_, u32>(0)
    })?;
    let mut set = Disputed::new();
    for row in rows {
        set.insert(row?);
    }
    Ok(set)
}

pub fn get_all_accounts(conn: &Connection) -> Result<Accounts> {
    let mut stmt =
        conn.prepare("SELECT client_id, available, held, total, locked FROM accounts")?;
    let rows = stmt.query_map([], |row| {
        let client_id: u32 = row.get(0)?;
        let available: String = row.get(1)?;
        let held: String = row.get(2)?;
        let total: String = row.get(3)?;
        let locked: i32 = row.get(4)?;
        #[allow(clippy::cast_possible_truncation)]
        Ok((client_id as u16, available, held, total, locked != 0))
    })?;

    let mut accounts = Accounts::new();
    for row in rows {
        let (client_id, available, held, total, locked) = row?;
        let account = Account {
            client: client_id,
            available: Decimal::from_str(&available).unwrap_or(Decimal::ZERO),
            held: Decimal::from_str(&held).unwrap_or(Decimal::ZERO),
            total: Decimal::from_str(&total).unwrap_or(Decimal::ZERO),
            locked,
        };
        accounts.insert(client_id, account);
    }
    Ok(accounts)
}
