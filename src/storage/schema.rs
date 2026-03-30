use anyhow::Result;
use rusqlite::Connection;

pub fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS transactions (
            tx_id       INTEGER NOT NULL PRIMARY KEY,
            client_id   INTEGER NOT NULL,
            tx_type     TEXT    NOT NULL,
            amount      TEXT    NOT NULL
        );

        CREATE TABLE IF NOT EXISTS accounts (
            client_id   INTEGER NOT NULL PRIMARY KEY,
            available   TEXT    NOT NULL,
            held        TEXT    NOT NULL,
            total       TEXT    NOT NULL,
            locked      INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS disputes (
            client_id   INTEGER NOT NULL,
            tx_id       INTEGER NOT NULL,
            PRIMARY KEY (client_id, tx_id)
        );

        CREATE TABLE IF NOT EXISTS checkpoint (
            id               INTEGER NOT NULL PRIMARY KEY CHECK (id = 1),
            last_byte_offset INTEGER NOT NULL DEFAULT 0
        );

        INSERT OR IGNORE INTO checkpoint (id, last_byte_offset) VALUES (1, 0);",
    )?;
    Ok(())
}
