use crate::types::Account;

use super::state::{row_rng, scramble_tx_id, ClientPool, LifecycleConfig};

#[must_use]
pub fn compute_expected(seed: u64, config: &LifecycleConfig) -> (Vec<Account>, u64) {
    let (pool, total_rows) = run_oracle(seed, config);
    (pool.into_accounts(), total_rows)
}

#[must_use]
pub fn run_oracle(seed: u64, config: &LifecycleConfig) -> (ClientPool, u64) {
    let mut pool = ClientPool::new(seed, config.clone());
    let mut tx_counter: u32 = 1;
    let mut row_idx: u64 = 0;

    loop {
        pool.step_lifecycle();
        if !pool.has_active_clients() {
            break;
        }

        let mut rng = row_rng(seed, row_idx);
        let tx_id = scramble_tx_id(tx_counter);
        tx_counter = tx_counter.wrapping_add(1);

        let row = pool.pick_transaction(&mut rng, tx_id);
        pool.apply_transaction(&row);
        row_idx += 1;
    }

    (pool, row_idx)
}
