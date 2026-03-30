use rand::Rng;

use crate::types::Account;

use super::state::{row_rng, ClientPool, NUM_CLIENTS};

#[must_use]
pub fn compute_expected(seed: u64, n_rows: u64) -> Vec<Account> {
    run_oracle(seed, n_rows).into_accounts()
}

#[must_use]
pub fn run_oracle(seed: u64, n_rows: u64) -> ClientPool {
    let mut pool = ClientPool::new(seed);
    let mut tx_counter: u32 = 1;

    for row_idx in 0..n_rows {
        let mut rng = row_rng(seed, row_idx);
        let client_idx = rng.gen_range(0..NUM_CLIENTS);
        let tx_id = tx_counter;
        tx_counter = tx_counter.wrapping_add(1);

        let row = pool.pick_transaction(&mut rng, client_idx, tx_id);
        pool.apply_transaction(&row);
    }

    pool
}
