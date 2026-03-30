use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use rand::rngs::SmallRng;
use rand::{Rng, SeedableRng};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

const FEISTEL_KEYS: [u32; 4] = [0xA5C3_E1F7, 0x3B9A_CA07, 0x7F4B_D2C9, 0xD1E8_F3A5];

/// Bijective permutation on u32 via a 4-round Feistel network.
/// Maps sequential counters to non-sequential but unique IDs,
/// ensuring the engine never accidentally relies on `tx_id` ordering.
#[must_use]
pub fn scramble_tx_id(counter: u32) -> u32 {
    let mut left = counter >> 16;
    let mut right = counter & 0xFFFF;
    for &k in &FEISTEL_KEYS {
        let f = ((right.wrapping_mul(k)) ^ (right >> 5)).wrapping_add(k) & 0xFFFF;
        let new_right = left ^ f;
        left = right;
        right = new_right;
    }
    (left << 16) | right
}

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

    /// Relative weight for random selection after coverage is met.
    /// `ChargebackDispute` is heavily down-weighted because each fire
    /// permanently locks a client, and at scale most accounts end up
    /// locked, making the rest of the test degenerate.
    const fn weight(self) -> u32 {
        match self {
            Self::ChargebackDispute => 1,
            _ => 10,
        }
    }

    /// Flat weighted table for random sampling via index.
    pub const WEIGHTED: &[Self] = &{
        // 9 cases * 10 + 1 case * 1 = 91 entries
        let mut table = [Self::OverdraftWithdraw; 91];
        let cases = Self::ALL;
        let mut i = 0;
        let mut pos = 0;
        while i < cases.len() {
            let w = cases[i].weight();
            let mut j = 0;
            while j < w {
                table[pos] = cases[i];
                pos += 1;
                j += 1;
            }
            i += 1;
        }
        table
    };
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
    pub client_id: u32,
    pub client_idx: usize,
    pub tx_id: u32,
    pub amount: Option<Decimal>,
}

// ---------------------------------------------------------------------------
// Lifecycle configuration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct LifecycleConfig {
    pub total_clients: u32,
    pub active_window: usize,
    pub budget_mean: f64,
    pub budget_std: f64,
    pub budget_min: u32,
    pub budget_max: u32,
    pub cooldown_min: u32,
    pub cooldown_max: u32,
}

impl Default for LifecycleConfig {
    fn default() -> Self {
        Self {
            total_clients: 5000,
            active_window: 1000,
            budget_mean: 500.0,
            budget_std: 500.0 / 3.0,
            budget_min: 10,
            budget_max: 1000,
            cooldown_min: 10,
            cooldown_max: 50,
        }
    }
}

/// Box-Muller transform: sample from N(mean, std) clamped to [min, max].
fn sample_budget(rng: &mut SmallRng, cfg: &LifecycleConfig) -> u32 {
    let u1: f64 = rng.gen_range(f64::MIN_POSITIVE..1.0);
    let u2: f64 = rng.gen_range(0.0..std::f64::consts::TAU);
    let z = (-2.0_f64 * u1.ln()).sqrt() * u2.cos();
    let raw = cfg.budget_mean + cfg.budget_std * z;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    { raw.round().clamp(f64::from(cfg.budget_min), f64::from(cfg.budget_max)) as u32 }
}

// ---------------------------------------------------------------------------
// Active client wrapper
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ActiveClient {
    client_id: u32,
    state: ClientState,
    budget_remaining: u32,
    pre_cooldown: u32,
}

impl ActiveClient {
    fn to_account(&self) -> crate::types::Account {
        crate::types::Account {
            client: self.client_id,
            available: self.state.available,
            held: self.state.held,
            total: self.state.available + self.state.held,
            locked: self.state.locked,
        }
    }
}

// ---------------------------------------------------------------------------
// Client pool with lifecycle management
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ClientPool {
    config: LifecycleConfig,
    budgets: Arc<Vec<u32>>,
    cooldowns: Arc<Vec<u32>>,
    next_to_activate: u32,
    active: Vec<ActiveClient>,
    archived: Vec<crate::types::Account>,
    total_locked: u32,
    pub coverage: CoverageTracker,
}

impl ClientPool {
    #[must_use]
    pub fn new(seed: u64, config: LifecycleConfig) -> Self {
        let mut rng = SmallRng::seed_from_u64(seed);

        let n = config.total_clients as usize;
        let mut budgets = Vec::with_capacity(n);
        let mut cooldowns = Vec::with_capacity(n);
        for _ in 0..n {
            budgets.push(sample_budget(&mut rng, &config));
            cooldowns.push(rng.gen_range(config.cooldown_min..=config.cooldown_max));
        }

        let mut pool = Self {
            config,
            budgets: Arc::new(budgets),
            cooldowns: Arc::new(cooldowns),
            next_to_activate: 0,
            active: Vec::new(),
            archived: Vec::new(),
            total_locked: 0,
            coverage: CoverageTracker::new(),
        };

        pool.fill_active_slots();
        pool
    }

    fn fill_active_slots(&mut self) {
        while self.active.len() < self.config.active_window
            && self.next_to_activate < self.config.total_clients
        {
            let idx = self.next_to_activate as usize;
            self.active.push(ActiveClient {
                client_id: self.next_to_activate,
                state: ClientState::new(),
                budget_remaining: self.budgets[idx],
                pre_cooldown: self.cooldowns[idx],
            });
            self.next_to_activate += 1;
        }
    }

    /// Retire exhausted clients, then activate pending ones to fill slots.
    pub fn step_lifecycle(&mut self) {
        let mut i = 0;
        while i < self.active.len() {
            if self.active[i].budget_remaining == 0 {
                let ac = self.active.swap_remove(i);
                self.archived.push(ac.to_account());
            } else {
                i += 1;
            }
        }
        self.fill_active_slots();
    }

    #[must_use]
    pub fn config(&self) -> &LifecycleConfig {
        &self.config
    }

    #[must_use]
    pub fn has_active_clients(&self) -> bool {
        !self.active.is_empty()
    }

    /// Snapshot-friendly clone: drops archived accounts (rebuilt during replay).
    #[must_use]
    pub fn clone_for_snapshot(&self) -> Self {
        Self {
            config: self.config.clone(),
            budgets: Arc::clone(&self.budgets),
            cooldowns: Arc::clone(&self.cooldowns),
            next_to_activate: self.next_to_activate,
            active: self.active.clone(),
            archived: Vec::new(),
            total_locked: self.total_locked,
            coverage: self.coverage.clone(),
        }
    }

    // -- transaction generation ------------------------------------------------

    /// Pick a random active client and generate a transaction row.
    pub fn pick_transaction(
        &mut self,
        rng: &mut SmallRng,
        tx_id: u32,
    ) -> LogicalRow {
        let active_idx = rng.gen_range(0..self.active.len());
        let ac = &self.active[active_idx];
        let client_id = ac.client_id;
        let locked = ac.state.locked;

        if locked {
            self.coverage.record(EdgeCase::TxOnLockedAccount);
            return LogicalRow {
                tx_type: "deposit",
                client_id,
                client_idx: active_idx,
                tx_id,
                amount: Some(random_amount(rng)),
            };
        }

        let roll: f64 = rng.gen_range(0.0..1.0);
        if roll < 0.50 {
            self.make_deposit(rng, active_idx, tx_id)
        } else if roll < 0.99 {
            self.make_valid_withdrawal(rng, active_idx, tx_id)
        } else {
            self.make_edge_case(rng, active_idx, tx_id)
        }
    }

    fn make_deposit(&self, rng: &mut SmallRng, idx: usize, tx_id: u32) -> LogicalRow {
        LogicalRow {
            tx_type: "deposit",
            client_id: self.active[idx].client_id,
            client_idx: idx,
            tx_id,
            amount: Some(random_amount(rng)),
        }
    }

    fn make_valid_withdrawal(
        &self,
        rng: &mut SmallRng,
        idx: usize,
        tx_id: u32,
    ) -> LogicalRow {
        let available = self.active[idx].state.available;
        if available.is_zero() {
            return self.make_deposit(rng, idx, tx_id);
        }
        let amount = valid_withdraw_amount(rng, available);
        LogicalRow {
            tx_type: "withdrawal",
            client_id: self.active[idx].client_id,
            client_idx: idx,
            tx_id,
            amount: Some(amount),
        }
    }

    fn make_edge_case(
        &mut self,
        rng: &mut SmallRng,
        preferred_idx: usize,
        tx_id: u32,
    ) -> LogicalRow {
        for &case in EdgeCase::ALL {
            if !self.coverage.is_covered(case)
                && let Some(row) = self.try_construct_any(case, rng, preferred_idx, tx_id)
            {
                self.coverage.record(case);
                return row;
            }
        }

        let idx = rng.gen_range(0..EdgeCase::WEIGHTED.len());
        let case = EdgeCase::WEIGHTED[idx];
        if let Some(row) = self.try_construct(case, rng, preferred_idx, tx_id) {
            self.coverage.record(case);
            return row;
        }

        for &case in EdgeCase::ALL {
            if let Some(row) = self.try_construct(case, rng, preferred_idx, tx_id) {
                self.coverage.record(case);
                return row;
            }
        }

        self.coverage.record_deferred();
        self.make_deposit(rng, preferred_idx, tx_id)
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
        for idx in 0..self.active.len() {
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
        idx: usize,
        tx_id: u32,
    ) -> Option<LogicalRow> {
        let client = &self.active[idx].state;
        let client_id = self.active[idx].client_id;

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
                    client_idx: idx,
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
                    client_idx: idx,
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
                    client_idx: idx,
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
                    client_idx: idx,
                    tx_id: ref_tx,
                    amount: None,
                })
            }
            EdgeCase::ChargebackDispute => {
                if client.locked {
                    return None;
                }
                if self.total_locked >= self.config.total_clients / 20 {
                    return None;
                }
                let ref_tx = client.first_disputed()?;
                Some(LogicalRow {
                    tx_type: "chargeback",
                    client_id,
                    client_idx: idx,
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
                    client_idx: idx,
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
                    client_idx: idx,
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
                    client_idx: idx,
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
                    client_idx: idx,
                    tx_id: ref_tx,
                    amount: None,
                })
            }
            EdgeCase::TxOnLockedAccount => {
                self.active
                    .iter()
                    .position(|ac| ac.state.locked)
                    .map(|locked_idx| LogicalRow {
                        tx_type: "deposit",
                        client_id: self.active[locked_idx].client_id,
                        client_idx: locked_idx,
                        tx_id,
                        amount: Some(random_amount(rng)),
                    })
            }
        }
    }

    // -- transaction application (oracle semantics) ----------------------------

    pub fn apply_transaction(&mut self, row: &LogicalRow) {
        let ac = &mut self.active[row.client_idx];
        let was_locked = ac.state.locked;

        if ac.state.locked {
            ac.budget_remaining = ac.budget_remaining.saturating_sub(1);
            return;
        }

        match row.tx_type {
            "deposit" => {
                let amount = row.amount.unwrap_or(Decimal::ZERO);
                ac.state.available += amount;
                ac.state.tx_amounts.insert(row.tx_id, amount);
                ac.state.deposit_tx_ids.push(row.tx_id);
            }
            "withdrawal" => {
                let amount = row.amount.unwrap_or(Decimal::ZERO);
                if ac.state.available >= amount {
                    ac.state.available -= amount;
                    ac.state.tx_amounts.insert(row.tx_id, amount);
                    ac.state.withdrawal_tx_ids.push(row.tx_id);
                }
            }
            "dispute" => {
                if ac.state.disputed.contains(&row.tx_id) {
                    ac.budget_remaining = ac.budget_remaining.saturating_sub(1);
                    return;
                }
                if let Some(&amount) = ac.state.tx_amounts.get(&row.tx_id)
                    && ac.state.available >= amount
                {
                    ac.state.available -= amount;
                    ac.state.held += amount;
                    ac.state.disputed.insert(row.tx_id);
                }
            }
            "resolve" => {
                if !ac.state.disputed.contains(&row.tx_id) {
                    ac.budget_remaining = ac.budget_remaining.saturating_sub(1);
                    return;
                }
                if let Some(&amount) = ac.state.tx_amounts.get(&row.tx_id)
                    && ac.state.held >= amount
                {
                    ac.state.held -= amount;
                    ac.state.available += amount;
                    ac.state.disputed.remove(&row.tx_id);
                }
            }
            "chargeback" => {
                if !ac.state.disputed.contains(&row.tx_id) {
                    ac.budget_remaining = ac.budget_remaining.saturating_sub(1);
                    return;
                }
                if let Some(&amount) = ac.state.tx_amounts.get(&row.tx_id)
                    && ac.state.held >= amount
                {
                    ac.state.held -= amount;
                }
                ac.state.disputed.remove(&row.tx_id);
                ac.state.locked = true;
            }
            _ => {}
        }

        if ac.state.locked && !was_locked {
            ac.budget_remaining = ac.pre_cooldown;
            self.total_locked += 1;
        } else {
            ac.budget_remaining = ac.budget_remaining.saturating_sub(1);
        }
    }

    // -- final account extraction -----------------------------------------------

    #[must_use]
    pub fn into_accounts(mut self) -> Vec<crate::types::Account> {
        for ac in self.active.drain(..) {
            self.archived.push(ac.to_account());
        }
        self.archived
    }
}
