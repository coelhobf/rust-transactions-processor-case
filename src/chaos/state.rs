use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rand::rngs::SmallRng;
use rand::{Rng, SeedableRng};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

pub const NUM_CLIENTS: usize = 1000;

#[must_use]
pub fn row_rng(master_seed: u64, row_index: u64) -> SmallRng {
    let s = master_seed
        .wrapping_add(row_index.wrapping_mul(6_364_136_223_846_793_005))
        .wrapping_add(1_442_695_040_888_963_407);
    SmallRng::seed_from_u64(s)
}

pub fn random_amount(rng: &mut SmallRng) -> Decimal {
    let raw: u64 = rng.gen_range(1..=999_999_999);
    Decimal::new(raw.cast_signed(), 4)
}

fn valid_withdraw_amount(rng: &mut SmallRng, available: Decimal) -> Decimal {
    let max_units = (available * Decimal::new(10_000, 0))
        .to_u64()
        .unwrap_or(1);
    if max_units == 0 {
        return Decimal::ZERO;
    }
    let units = rng.gen_range(1..=max_units);
    Decimal::new(units.cast_signed(), 4)
}

#[must_use]
pub fn format_amount_padded(amount: Decimal) -> String {
    let s = format!("{amount:.4}");
    let (int_part, frac_part) = s.split_once('.').unwrap_or((&s, "0000"));
    debug_assert!(
        int_part.len() <= 10,
        "amount integer part exceeds 10 digits: {int_part}"
    );
    format!("{int_part:0>10}.{frac_part}")
}

// ---------------------------------------------------------------------------
// Edge cases
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeCase {
    OverdraftWithdraw,
    DisputeDeposit,
    ResolveDispute,
    ChargebackDispute,
    DisputeNonexistent,
    DisputeAlreadyDisputed,
    ResolveNonDisputed,
    ChargebackNonDisputed,
    TxOnLockedAccount,
    DisputeWithdrawal,
}

impl EdgeCase {
    pub const ALL: &[Self] = &[
        Self::OverdraftWithdraw,
        Self::DisputeDeposit,
        Self::ResolveDispute,
        Self::ChargebackDispute,
        Self::DisputeNonexistent,
        Self::DisputeAlreadyDisputed,
        Self::ResolveNonDisputed,
        Self::ChargebackNonDisputed,
        Self::TxOnLockedAccount,
        Self::DisputeWithdrawal,
    ];
}

impl std::fmt::Display for EdgeCase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

// ---------------------------------------------------------------------------
// Coverage tracker
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CoverageTracker {
    counts: HashMap<EdgeCase, u64>,
    deferred: u64,
}

impl CoverageTracker {
    fn new() -> Self {
        let counts = EdgeCase::ALL.iter().map(|&c| (c, 0u64)).collect();
        Self {
            counts,
            deferred: 0,
        }
    }

    pub fn record(&mut self, case: EdgeCase) {
        *self.counts.entry(case).or_insert(0) += 1;
    }

    fn record_deferred(&mut self) {
        self.deferred += 1;
    }

    fn is_covered(&self, case: EdgeCase) -> bool {
        self.counts.get(&case).copied().unwrap_or(0) > 0
    }

    #[must_use]
    pub fn all_covered(&self) -> bool {
        EdgeCase::ALL.iter().all(|c| self.is_covered(*c))
    }

    #[must_use]
    pub fn report(&self) -> String {
        let mut lines = Vec::new();
        for &case in EdgeCase::ALL {
            let count = self.counts.get(&case).copied().unwrap_or(0);
            let mark = if count > 0 { "Y" } else { "N" };
            lines.push(format!("  [{mark}] {case}: {count} fires"));
        }
        lines.push(format!(
            "  Deferred (no eligible client): {} cases",
            self.deferred
        ));
        lines.join("\n")
    }
}

// ---------------------------------------------------------------------------
// Per-client state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ClientState {
    pub available: Decimal,
    pub held: Decimal,
    pub locked: bool,
    pub touched: bool,
    tx_amounts: BTreeMap<u32, Decimal>,
    deposit_tx_ids: Vec<u32>,
    withdrawal_tx_ids: Vec<u32>,
    disputed: BTreeSet<u32>,
}

impl ClientState {
    fn new() -> Self {
        Self {
            available: Decimal::ZERO,
            held: Decimal::ZERO,
            locked: false,
            touched: false,
            tx_amounts: BTreeMap::new(),
            deposit_tx_ids: Vec::new(),
            withdrawal_tx_ids: Vec::new(),
            disputed: BTreeSet::new(),
        }
    }

    fn first_undisputed_deposit(&self) -> Option<u32> {
        self.deposit_tx_ids
            .iter()
            .find(|id| !self.disputed.contains(id))
            .copied()
    }

    fn first_undisputed_withdrawal(&self) -> Option<u32> {
        self.withdrawal_tx_ids
            .iter()
            .find(|id| !self.disputed.contains(id))
            .copied()
    }

    fn first_disputed(&self) -> Option<u32> {
        self.disputed.iter().next().copied()
    }

    fn first_undisputed_tx(&self) -> Option<u32> {
        self.tx_amounts
            .keys()
            .find(|id| !self.disputed.contains(id))
            .copied()
    }
}

// ---------------------------------------------------------------------------
// Logical row (generated transaction before formatting)
// ---------------------------------------------------------------------------

pub struct LogicalRow {
    pub tx_type: &'static str,
    pub client_id: u16,
    pub client_idx: usize,
    pub tx_id: u32,
    pub amount: Option<Decimal>,
}

// ---------------------------------------------------------------------------
// Client pool
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ClientPool {
    clients: Vec<ClientState>,
    client_ids: Vec<u16>,
    pub coverage: CoverageTracker,
}

impl ClientPool {
    #[must_use]
    pub fn new(seed: u64) -> Self {
        let mut rng = SmallRng::seed_from_u64(seed);
        let mut ids = Vec::with_capacity(NUM_CLIENTS);
        let mut used_ids = HashSet::with_capacity(NUM_CLIENTS);
        while ids.len() < NUM_CLIENTS {
            let id: u16 = rng.gen_range(0..=u16::MAX);
            if used_ids.insert(id) {
                ids.push(id);
            }
        }

        let clients = (0..NUM_CLIENTS).map(|_| ClientState::new()).collect();

        Self {
            clients,
            client_ids: ids,
            coverage: CoverageTracker::new(),
        }
    }

    #[must_use]
    pub fn num_clients(&self) -> usize {
        NUM_CLIENTS
    }

    #[must_use]
    pub fn client_id(&self, idx: usize) -> u16 {
        self.client_ids[idx]
    }

    // -- transaction generation ------------------------------------------------

    pub fn pick_transaction(
        &mut self,
        rng: &mut SmallRng,
        client_idx: usize,
        tx_id: u32,
    ) -> LogicalRow {
        let locked = self.clients[client_idx].locked;
        let client_id = self.client_ids[client_idx];

        if locked {
            self.coverage.record(EdgeCase::TxOnLockedAccount);
            return LogicalRow {
                tx_type: "deposit",
                client_id,
                client_idx,
                tx_id,
                amount: Some(random_amount(rng)),
            };
        }

        let roll: f64 = rng.gen_range(0.0..1.0);
        if roll < 0.50 {
            self.make_deposit(rng, client_idx, tx_id)
        } else if roll < 0.99 {
            self.make_valid_withdrawal(rng, client_idx, tx_id)
        } else {
            self.make_edge_case(rng, client_idx, tx_id)
        }
    }

    fn make_deposit(&self, rng: &mut SmallRng, client_idx: usize, tx_id: u32) -> LogicalRow {
        LogicalRow {
            tx_type: "deposit",
            client_id: self.client_ids[client_idx],
            client_idx,
            tx_id,
            amount: Some(random_amount(rng)),
        }
    }

    fn make_valid_withdrawal(
        &self,
        rng: &mut SmallRng,
        client_idx: usize,
        tx_id: u32,
    ) -> LogicalRow {
        let available = self.clients[client_idx].available;
        if available.is_zero() {
            return self.make_deposit(rng, client_idx, tx_id);
        }
        let amount = valid_withdraw_amount(rng, available);
        LogicalRow {
            tx_type: "withdrawal",
            client_id: self.client_ids[client_idx],
            client_idx,
            tx_id,
            amount: Some(amount),
        }
    }

    fn make_edge_case(
        &mut self,
        rng: &mut SmallRng,
        client_idx: usize,
        tx_id: u32,
    ) -> LogicalRow {
        for &case in EdgeCase::ALL {
            if !self.coverage.is_covered(case)
                && let Some(row) = self.try_construct_any(case, rng, client_idx, tx_id)
            {
                self.coverage.record(case);
                return row;
            }
        }

        let idx = rng.gen_range(0..EdgeCase::ALL.len());
        let case = EdgeCase::ALL[idx];
        if let Some(row) = self.try_construct(case, rng, client_idx, tx_id) {
            self.coverage.record(case);
            return row;
        }

        for &case in EdgeCase::ALL {
            if let Some(row) = self.try_construct(case, rng, client_idx, tx_id) {
                self.coverage.record(case);
                return row;
            }
        }

        self.coverage.record_deferred();
        self.make_deposit(rng, client_idx, tx_id)
    }

    fn try_construct_any(
        &self,
        case: EdgeCase,
        rng: &mut SmallRng,
        preferred_idx: usize,
        tx_id: u32,
    ) -> Option<LogicalRow> {
        if let Some(row) = self.try_construct(case, rng, preferred_idx, tx_id) {
            return Some(row);
        }
        for idx in 0..NUM_CLIENTS {
            if idx != preferred_idx
                && let Some(row) = self.try_construct(case, rng, idx, tx_id)
            {
                return Some(row);
            }
        }
        None
    }

    #[allow(clippy::too_many_lines)]
    fn try_construct(
        &self,
        case: EdgeCase,
        rng: &mut SmallRng,
        client_idx: usize,
        tx_id: u32,
    ) -> Option<LogicalRow> {
        let client = &self.clients[client_idx];
        let client_id = self.client_ids[client_idx];

        match case {
            EdgeCase::OverdraftWithdraw => {
                if client.locked {
                    return None;
                }
                let overdraft = if client.available.is_zero() {
                    random_amount(rng)
                } else {
                    client.available + random_amount(rng)
                };
                Some(LogicalRow {
                    tx_type: "withdrawal",
                    client_id,
                    client_idx,
                    tx_id,
                    amount: Some(overdraft),
                })
            }
            EdgeCase::DisputeDeposit => {
                if client.locked {
                    return None;
                }
                let ref_tx = client.first_undisputed_deposit()?;
                let &amt = client.tx_amounts.get(&ref_tx)?;
                if client.available < amt {
                    return None;
                }
                Some(LogicalRow {
                    tx_type: "dispute",
                    client_id,
                    client_idx,
                    tx_id: ref_tx,
                    amount: None,
                })
            }
            EdgeCase::DisputeWithdrawal => {
                if client.locked {
                    return None;
                }
                let ref_tx = client.first_undisputed_withdrawal()?;
                let &amt = client.tx_amounts.get(&ref_tx)?;
                if client.available < amt {
                    return None;
                }
                Some(LogicalRow {
                    tx_type: "dispute",
                    client_id,
                    client_idx,
                    tx_id: ref_tx,
                    amount: None,
                })
            }
            EdgeCase::ResolveDispute => {
                if client.locked {
                    return None;
                }
                let ref_tx = client.first_disputed()?;
                let &amt = client.tx_amounts.get(&ref_tx)?;
                if client.held < amt {
                    return None;
                }
                Some(LogicalRow {
                    tx_type: "resolve",
                    client_id,
                    client_idx,
                    tx_id: ref_tx,
                    amount: None,
                })
            }
            EdgeCase::ChargebackDispute => {
                if client.locked {
                    return None;
                }
                let ref_tx = client.first_disputed()?;
                Some(LogicalRow {
                    tx_type: "chargeback",
                    client_id,
                    client_idx,
                    tx_id: ref_tx,
                    amount: None,
                })
            }
            EdgeCase::DisputeNonexistent => {
                if client.locked {
                    return None;
                }
                let fake = tx_id.wrapping_add(1_000_000_000);
                Some(LogicalRow {
                    tx_type: "dispute",
                    client_id,
                    client_idx,
                    tx_id: fake,
                    amount: None,
                })
            }
            EdgeCase::DisputeAlreadyDisputed => {
                if client.locked {
                    return None;
                }
                let ref_tx = client.first_disputed()?;
                Some(LogicalRow {
                    tx_type: "dispute",
                    client_id,
                    client_idx,
                    tx_id: ref_tx,
                    amount: None,
                })
            }
            EdgeCase::ResolveNonDisputed => {
                if client.locked {
                    return None;
                }
                let ref_tx = client
                    .first_undisputed_tx()
                    .unwrap_or(tx_id.wrapping_add(1_000_000_000));
                Some(LogicalRow {
                    tx_type: "resolve",
                    client_id,
                    client_idx,
                    tx_id: ref_tx,
                    amount: None,
                })
            }
            EdgeCase::ChargebackNonDisputed => {
                if client.locked {
                    return None;
                }
                let ref_tx = client
                    .first_undisputed_tx()
                    .unwrap_or(tx_id.wrapping_add(1_000_000_000));
                Some(LogicalRow {
                    tx_type: "chargeback",
                    client_id,
                    client_idx,
                    tx_id: ref_tx,
                    amount: None,
                })
            }
            EdgeCase::TxOnLockedAccount => {
                self.clients
                    .iter()
                    .position(|c| c.locked)
                    .map(|locked_idx| LogicalRow {
                        tx_type: "deposit",
                        client_id: self.client_ids[locked_idx],
                        client_idx: locked_idx,
                        tx_id,
                        amount: Some(random_amount(rng)),
                    })
            }
        }
    }

    // -- transaction application (oracle semantics) ----------------------------

    pub fn apply_transaction(&mut self, row: &LogicalRow) {
        let client = &mut self.clients[row.client_idx];
        client.touched = true;

        if client.locked {
            return;
        }

        match row.tx_type {
            "deposit" => {
                let amount = row.amount.unwrap_or(Decimal::ZERO);
                client.available += amount;
                client.tx_amounts.insert(row.tx_id, amount);
                client.deposit_tx_ids.push(row.tx_id);
            }
            "withdrawal" => {
                let amount = row.amount.unwrap_or(Decimal::ZERO);
                if client.available >= amount {
                    client.available -= amount;
                    client.tx_amounts.insert(row.tx_id, amount);
                    client.withdrawal_tx_ids.push(row.tx_id);
                }
            }
            "dispute" => {
                if client.disputed.contains(&row.tx_id) {
                    return;
                }
                if let Some(&amount) = client.tx_amounts.get(&row.tx_id)
                    && client.available >= amount
                {
                    client.available -= amount;
                    client.held += amount;
                    client.disputed.insert(row.tx_id);
                }
            }
            "resolve" => {
                if !client.disputed.contains(&row.tx_id) {
                    return;
                }
                if let Some(&amount) = client.tx_amounts.get(&row.tx_id)
                    && client.held >= amount
                {
                    client.held -= amount;
                    client.available += amount;
                    client.disputed.remove(&row.tx_id);
                }
            }
            "chargeback" => {
                if !client.disputed.contains(&row.tx_id) {
                    return;
                }
                if let Some(&amount) = client.tx_amounts.get(&row.tx_id)
                    && client.held >= amount
                {
                    client.held -= amount;
                }
                client.disputed.remove(&row.tx_id);
                client.locked = true;
            }
            _ => {}
        }
    }

    // -- final account extraction -----------------------------------------------

    #[must_use]
    pub fn into_accounts(self) -> Vec<crate::types::Account> {
        self.client_ids
            .iter()
            .enumerate()
            .filter(|(i, _)| self.clients[*i].touched)
            .map(|(i, &id)| {
                let c = &self.clients[i];
                crate::types::Account {
                    client: id,
                    available: c.available,
                    held: c.held,
                    total: c.available + c.held,
                    locked: c.locked,
                }
            })
            .collect()
    }
}
