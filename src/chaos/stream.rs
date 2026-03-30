use std::collections::VecDeque;
use std::io::{self, Read};

use super::state::{
    format_amount_padded, row_rng, scramble_tx_id, ClientPool, LifecycleConfig, LogicalRow,
};

pub const CSV_HEADER: &[u8] = b"type,client,tx,amount\n";
pub const HEADER_LEN: u64 = CSV_HEADER.len() as u64;
pub const ROW_SIZE: u64 = 46;

const SNAPSHOT_INTERVAL: u64 = 100_000;

#[must_use]
pub fn format_row(row: &LogicalRow) -> Vec<u8> {
    let amount_str = match row.amount {
        Some(a) => format_amount_padded(a),
        None => " ".repeat(15),
    };
    let bytes = format!(
        "{:<10},{:07},{:010},{amount_str}\n",
        row.tx_type, row.client_id, row.tx_id,
    )
    .into_bytes();
    #[allow(clippy::cast_possible_truncation)]
    let expected = ROW_SIZE as usize;
    debug_assert_eq!(
        bytes.len(),
        expected,
        "row not {ROW_SIZE} bytes: {:?}",
        String::from_utf8_lossy(&bytes)
    );
    bytes
}

// ---------------------------------------------------------------------------

#[derive(Clone)]
struct Snapshot {
    row_index: u64,
    tx_counter: u32,
    pool: ClientPool,
}

pub struct SeededStream {
    seed: u64,
    row_index: u64,
    buf: VecDeque<u8>,
    pool: ClientPool,
    tx_counter: u32,
    header_emitted: bool,
    snapshots: Vec<Snapshot>,
    done: bool,
}

impl SeededStream {
    #[must_use]
    pub fn new(seed: u64, config: LifecycleConfig) -> Self {
        Self {
            seed,
            row_index: 0,
            buf: VecDeque::new(),
            pool: ClientPool::new(seed, config),
            tx_counter: 1,
            header_emitted: false,
            snapshots: Vec::new(),
            done: false,
        }
    }

    #[must_use]
    pub fn pool(&self) -> &ClientPool {
        &self.pool
    }

    #[must_use]
    pub fn into_pool(self) -> ClientPool {
        self.pool
    }

    #[must_use]
    pub fn row_index(&self) -> u64 {
        self.row_index
    }

    fn maybe_snapshot(&mut self) {
        if self.row_index > 0 && self.row_index.is_multiple_of(SNAPSHOT_INTERVAL) {
            self.snapshots.push(Snapshot {
                row_index: self.row_index,
                tx_counter: self.tx_counter,
                pool: self.pool.clone_for_snapshot(),
            });
        }
    }

    /// Returns None when all clients have completed their lifecycles.
    fn generate_next_row(&mut self) -> Option<Vec<u8>> {
        self.maybe_snapshot();

        self.pool.step_lifecycle();
        if !self.pool.has_active_clients() {
            self.done = true;
            return None;
        }

        let mut rng = row_rng(self.seed, self.row_index);
        let tx_id = scramble_tx_id(self.tx_counter);
        self.tx_counter = self.tx_counter.wrapping_add(1);

        let row = self.pool.pick_transaction(&mut rng, tx_id);
        self.pool.apply_transaction(&row);
        self.row_index += 1;

        Some(format_row(&row))
    }

    pub fn advance_state_only(&mut self) {
        self.maybe_snapshot();

        self.pool.step_lifecycle();
        if !self.pool.has_active_clients() {
            self.done = true;
            return;
        }

        let mut rng = row_rng(self.seed, self.row_index);
        let tx_id = scramble_tx_id(self.tx_counter);
        self.tx_counter = self.tx_counter.wrapping_add(1);

        let row = self.pool.pick_transaction(&mut rng, tx_id);
        self.pool.apply_transaction(&row);
        self.row_index += 1;
    }

    pub fn reset_to_row(&mut self, target_row: u64) {
        let (start_row, start_counter, start_pool) = self
            .snapshots
            .iter()
            .rev()
            .find(|s| s.row_index <= target_row)
            .map_or_else(
                || {
                    (
                        0,
                        1,
                        ClientPool::new(self.seed, self.pool.config().clone()),
                    )
                },
                |s| (s.row_index, s.tx_counter, s.pool.clone()),
            );

        self.pool = start_pool;
        self.tx_counter = start_counter;
        self.row_index = start_row;
        self.done = false;

        while self.row_index < target_row && !self.done {
            self.advance_state_only();
        }

        self.buf.clear();
        self.header_emitted = true;

        #[allow(clippy::cast_possible_truncation)]
        let expected_counter = 1u32.wrapping_add(target_row as u32);
        debug_assert_eq!(
            self.tx_counter,
            expected_counter,
            "tx_counter out of sync after reset to row {target_row}"
        );
    }
}

impl Read for SeededStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }

        if !self.header_emitted {
            self.buf.extend(CSV_HEADER);
            self.header_emitted = true;
        }

        while self.buf.is_empty() {
            if self.done {
                return Ok(0);
            }
            match self.generate_next_row() {
                Some(row_bytes) => self.buf.extend(row_bytes),
                None => return Ok(0),
            }
        }

        let n = buf.len().min(self.buf.len());
        for (i, b) in self.buf.drain(..n).enumerate() {
            buf[i] = b;
        }
        Ok(n)
    }
}
