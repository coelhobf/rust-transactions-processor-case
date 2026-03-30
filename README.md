# Payments Engine

A Rust payments engine that reads a CSV file of financial transactions, processes them through an async actor model, and outputs final client account balances to stdout. The engine persists state in SQLite with byte-offset checkpointing, making it crash-safe and resumable after interruption.

## Building and Running

```bash
cargo build --release
cargo run --release -- transactions.csv > accounts.csv
```

The only required argument is the CSV file path (positional). By default the engine uses an ephemeral database in the OS temp directory, cleaned up after the run completes, so consecutive invocations are fully stateless. To enable persistent crash recovery (resume after interruption), set `ENGINE_DB_PATH` to an explicit path:

All diagnostic output goes to stderr. Control verbosity with `RUST_LOG`:

```bash
RUST_LOG=debug cargo run -- transactions.csv > accounts.csv
```

JSON-line structured logs are available via `LOG_FORMAT=json`:

```bash
LOG_FORMAT=json RUST_LOG=error,transactions_processor::metrics=info \
  cargo run -- transactions.csv > accounts.csv 2> metrics.jsonl
```

## Architecture

```
CSV File
   |
   v
[Dispatcher]  -- reads rows, checks cancel, routes by client_id
   |                     |
   |              [client_01 actor] --+
   |              [client_02 actor] --+--> [Writer Task] --> SQLite DB
   |              [client_N  actor] --+     (batched inserts, atomic flush)
   |
   +--- on shutdown: collect all Account states --> write CSV to stdout
```

### Dispatcher (`engine/dispatcher.rs`)

Reads the CSV header once, then enters a loop that:

1. Checks the `CancellationToken` **before** reading the next record.
2. Calls `csv_reader.read_record()` to consume one row.
3. Deserializes it into a `Transaction`.
4. Lazily spawns a per-client actor on first encounter.
5. Sends the transaction to the actor's bounded channel (capacity 512).

On shutdown (cancel or EOF), the dispatcher sends `Shutdown` to every actor, collects all returned `Account` states, and sends `FlushAndShutdown` with the final byte offset to the writer.

**Why `read_record()` instead of a `for` iterator?**

My first implementation used `for (i, result) in csv_reader.records().enumerate()`. In Rust, `for x in iter` desugars to calling `iter.next()` before entering the loop body. When the cancel check was inside the body, `.next()` had already consumed the record from the CSV reader, advancing its internal byte position. If cancel fired at that point, the loop would break without dispatching the record, but `csv_reader.position()` had already advanced past it. The checkpoint written on shutdown would skip that row, silently losing one transaction. The fix is to check cancel **before** calling `read_record()`, so no record is ever consumed without being dispatched.

### Per-Client Actor (`engine/actor.rs`)

Each client gets its own Tokio task that owns:

- An `Account` struct (available, held, total, locked).
- A `HashSet<TransactionId>` of actively disputed transaction IDs.
- A `HashMap<TransactionId, Decimal>` of locally cached deposit/withdrawal amounts (the "local_txs" cache).

Messages are processed in strict arrival order. For dispute/resolve/chargeback, the actor first checks `local_txs` for the original transaction amount; if not found (because the transaction was from a previous session), it falls back to a read-only SQLite connection.

On `Shutdown`, the actor sends its final `Account` and `Disputed` set to the writer.

### Writer (`engine/writer.rs`)

A single Tokio task owns the write-side `rusqlite::Connection`. It batches up to 64 `InsertTransaction` commands into one SQLite transaction for throughput. Transactions use `INSERT OR IGNORE` so re-processing after a crash is idempotent.

On `FlushAndShutdown`, the writer performs an **atomic** SQLite transaction that:

1. Flushes any remaining insert batch.
2. Upserts every actor's final `Account` state.
3. Replaces the `disputes` table entries for each client (delete + re-insert).
4. Writes the checkpoint byte offset.
5. Commits.

This atomicity guarantee means that after a crash, the checkpoint, account balances, and dispute sets are always consistent with each other.

### Storage (`storage/`)

SQLite is opened with `PRAGMA journal_mode=WAL` and `PRAGMA synchronous=NORMAL` for crash safety with good write throughput. The schema has four tables:

| Table | Purpose |
|---|---|
| `transactions` | All deposits and withdrawals (`tx_id` PK, `INSERT OR IGNORE`) |
| `accounts` | Latest account balances per client (`client_id` PK, upsert) |
| `disputes` | Active dispute set per client (`client_id, tx_id` composite PK) |
| `checkpoint` | Single row storing the last committed CSV byte offset |

Monetary values are stored as TEXT to preserve `rust_decimal::Decimal` precision across serialization boundaries.

### Metrics (`metrics.rs`)

Uses the `metrics` crate facade with `metrics_util::debugging::DebuggingRecorder`. A background task logs metric snapshots every 30 seconds at INFO level. The recorder is lock-free; counter increments on the hot path incur no blocking.

| Counter | Labels | Description |
|---|---|---|
| `transactions_processed_total` | `type` | Successfully processed transactions |
| `transactions_failed_total` | `reason` | Failed/skipped transactions |
| `disputes_opened_total` | -- | Disputes successfully opened |
| `disputes_resolved_total` | -- | Disputes resolved |
| `chargebacks_total` | -- | Chargebacks executed |
| `accounts_locked_total` | -- | Accounts permanently locked |
| `accounts_created_total` | -- | New client accounts created |

### Signal Handling (`main.rs`)

On Unix, the engine installs handlers for both `SIGTERM` and `Ctrl-C` via `tokio::signal::unix::signal(SignalKind::terminate())` and `tokio::signal::ctrl_c()`. Either signal cancels the shared `CancellationToken`, triggering graceful shutdown: the dispatcher stops reading, actors drain their channels, and the writer flushes all state atomically.

On non-Unix platforms, only `Ctrl-C` is handled.

## Crash Recovery

The engine survives both graceful termination (`SIGTERM`) and abrupt kills (`SIGKILL`) without data loss or corruption.

### Graceful shutdown (SIGTERM / Ctrl-C)

1. Cancel token fires.
2. Dispatcher stops reading (before consuming the next record).
3. Each actor finishes processing its channel, sends `UpsertAccount` with its final state and disputed set.
4. Writer atomically flushes accounts + disputes + checkpoint in one SQLite transaction.
5. On restart, the engine seeks to the checkpoint and resumes.

### Abrupt kill (SIGKILL)

1. No cleanup code runs.
2. SQLite WAL mode guarantees that committed transactions survive; uncommitted writes are rolled back automatically on next open.
3. The checkpoint may be stale (pointing before the last batch of transactions).
4. On restart, the engine re-processes rows from the stale checkpoint. `INSERT OR IGNORE` in the writer makes re-processing idempotent for the transactions table. Account balances and disputes are recomputed from scratch for the re-processed tail.

### Dispute set persistence

The `disputed` `HashSet` per actor (tracking which transactions are under active dispute) is persisted to the `disputes` table atomically alongside account balances and the checkpoint. Without this, a crash mid-dispute would lose the dispute state, causing the engine to either re-accept an already-disputed transaction or reject a resolve for a transaction it no longer knows is disputed. This was a bug found and fixed during chaos testing.

## Assumptions and Design Decisions

### Transaction semantics

1. **Dispute on withdrawals**: Withdrawals can be disputed using the same hold/release logic as deposits. Per the spec, available funds decrease by the disputed amount unconditionally -- available may go negative during a dispute, correctly modeling funds under investigation (e.g., a deposit is disputed after the client has already withdrawn part of it).

2. **Double-dispute**: Disputing an already-disputed transaction returns `DuplicateDispute` and has no effect on balances.

3. **Dispute of non-deposit/withdrawal**: Only deposits and withdrawals are stored in the transactions table. Disputes referencing a dispute/resolve/chargeback row ID will fail with `UnknownTransaction`.

4. **Locked account**: Once locked via chargeback, an account rejects all further transactions of any type, including disputes referencing transactions that pre-date the lock. The lock is permanent.

5. **Transaction ID uniqueness**: Globally unique across all clients. The same `tx_id` never appears twice as a deposit or withdrawal. If it does, `INSERT OR IGNORE` silently skips the duplicate in the writer, but the actor has already applied the balance change in memory. This means true transaction ID collisions would corrupt balances -- the system assumes the input guarantees uniqueness.

6. **Negative amounts**: The custom serde deserializer `decimal_non_negative` rejects negative values. Rows with negative amounts fail parsing and are skipped with a warning.

7. **Empty amount field**: Dispute, resolve, and chargeback rows may have an empty amount field. The deserializer treats empty strings as `Decimal::ZERO`. The actor ignores the amount field for these transaction types and looks up the original deposit/withdrawal amount instead.

### Checkpointing and seeking

8. **Header handling on resume**: The dispatcher always reads the CSV header first (to get column names for typed deserialization), then seeks to the checkpoint position if it's past the header. This means the header is never part of the checkpoint offset -- it's always consumed separately.

9. **Checkpoint granularity**: The checkpoint records the byte offset of the first row that was NOT processed. This is precise to the row level. On resume, the engine re-reads from exactly that byte, with no overlap or gap.

10. **Account state on resume**: All previously persisted accounts are loaded from SQLite at startup and passed to the dispatcher. When an actor spawns for a client that existed in a previous run, it starts with the persisted account state rather than zeroed balances.

### Concurrency

11. **Actor isolation**: Each client's state is fully owned by its actor. No locking is needed. The dispatcher's routing (by `client_id`) guarantees that transactions for the same client are processed sequentially.

12. **Read-only connections**: Each actor opens its own read-only SQLite connection for dispute lookups (to find the original amount of a transaction from a prior session). This avoids contention with the writer's write-connection. SQLite WAL mode allows concurrent readers and a single writer.

13. **Channel backpressure**: Actor channels have a capacity of 512 messages. The writer channel has a capacity of 1024. If an actor is slow to process, the dispatcher blocks on `sender.send().await`, naturally throttling the read rate.

### Precision

14. **Decimal arithmetic**: All monetary values use `rust_decimal::Decimal` (128-bit decimal floating point). This eliminates IEEE 754 binary float representation errors (`0.1 + 0.2 != 0.3`) that are unacceptable in financial systems. Output values preserve up to 4 decimal places.

### Spec deviations

15. **`ClientId` widened from `u16` to `u32`**: The original spec defines client IDs as `u16` (max 65,535). This was widened to `u32` to support the chaos test harness's client lifecycle model, which simulates millions of unique clients over a single run. The engine is width-agnostic -- it routes by value, not by range -- so any valid `u16` CSV still parses correctly. The chaos generator's fixed-width CSV format uses 7-digit zero-padded client IDs (`{:07}`) to support up to 9,999,999 unique clients.

## Testing

```bash
cargo test                                              # unit + integration
cargo run --features chaos --bin chaos --release -- \
  --seed 42 --clients 5000 --kills 5                    # chaos test
```

### Unit tests (`src/lib_tests.rs`)

34 tests covering: CSV empty/negative amount deserialization, `Account` construction, `write_accounts` CSV output, `lookup_original_amount` with local cache and DB fallback, all `process_actor_transaction` paths (deposit, withdrawal, insufficient funds, dispute, resolve, chargeback, locked account, double dispute, unknown transaction, client mismatch), storage CRUD (insert/get transaction, upsert account, checkpoint, disputes), and `Engine::new`.

### Integration tests (`tests/integration.rs`)

10 async tests running the full engine against fixture CSV files:

| Fixture pair | Scenario |
|---|---|
| `transactions_1` / `accounts_1` | Basic deposits and withdrawals |
| `transactions_2` / `accounts_2` | Dispute then resolve |
| `transactions_3` / `accounts_3` | Dispute then chargeback |
| `transactions_4` / `accounts_4` | Error cases (bad types, wrong client) |
| `transactions_5` / `accounts_5` | Locked account rejects further txs |
| `transactions_6` / `accounts_6` | Dispute after partial withdrawal, then resolve |
| `transactions_7` / `accounts_7` | Dispute after partial withdrawal, then chargeback (negative available) |
| `basic.csv` | Deposit + failed withdrawal (insufficient funds) |
| `dispute_lifecycle.csv` | Full dispute/resolve and dispute/chargeback lifecycle |
| `checkpoint_resume` | Two full runs on the same DB produce identical output |

### Chaos test harness (`tools/chaos.rs`)

A subprocess-level test that kills the engine at random points and verifies correctness against a deterministic oracle. Requires `--features chaos`.

```bash
cargo run --features chaos --bin chaos --release -- \
  --seed 42 --clients 5000 --active 1000 --kills 5
```

**Phase A -- Independent kill+verify**: Cleans the DB, spawns the engine, kills it after a random delay, then resumes to completion and verifies all accounts match the oracle. Repeats until minimums are met: at least 2 early kills (1-50ms), 2 mid kills (500ms-2s), 1 late kill (3-10s), 2 SIGTERMs, and 2 SIGKILLs.

**Phase B -- Multi-kill accumulative**: Starts with a clean DB, kills the engine `--kills` times without resetting, accumulating state across multiple crash/resume cycles. After all kills, runs to completion and verifies. This tests that compounding state from many partial sessions stays consistent.

**Phase C -- Idempotency**: Clean run, then clears all DB tables (transactions, accounts, disputes) and resets the checkpoint to 0. Runs the engine again on the same CSV. Compares the two outputs and asserts they are identical, verifying deterministic behavior.

**Coverage check**: After all phases, prints the edge case coverage report from the generator. The test fails if any of the 10 edge case categories has 0 fires.

## Bugs Found During Chaos Testing

The chaos harness found three bugs that would not have been caught by conventional testing:

1. **Dispatcher cancel race (row loss)**: The `for` loop iterator called `.next()` before the cancel check, consuming a CSV record that was then dropped on break. The checkpoint advanced past the dropped row, permanently losing one transaction per graceful shutdown. Fixed by switching to an explicit `loop` with `read_record()`, checking cancel before reading.

2. **Non-persisted dispute set**: The actor's in-memory `HashSet<TransactionId>` of active disputes was not saved to the database. After a crash and restart, the dispute set was empty, causing previously disputed transactions to be re-disputable and resolves/chargebacks for active disputes to fail. Fixed by adding a `disputes` table and persisting it atomically with accounts and the checkpoint.

3. **Non-deterministic oracle iteration**: `HashSet`/`HashMap` in the oracle's `ClientState` caused different iteration orders across processes, making the oracle and engine disagree on which transaction to select for edge cases like "resolve the first disputed transaction". Fixed by switching to `BTreeSet`/ `BTreeMap`.

---

## Appendix: Chaos Test Harness -- Detailed Design

### Overview

The chaos test harness (`tools/chaos.rs`) is a subprocess-level correctness verifier. It generates a deterministic CSV stream, computes expected account states via a synchronous oracle, then repeatedly spawns the payments engine, kills it at random points, resumes it, and verifies that the final output matches the oracle exactly. The system is fully deterministic: given the same seed and configuration, it produces identical CSV data, oracle accounts, and test outcomes.

### Client Lifecycle Model

Rather than using a fixed pool of clients, the generator models realistic client lifecycles:

**States:**

```
[Pending] --slot available--> [Active] --budget exhausted--> [Graduated] --> archived
                                  |
                                  +--chargeback locks account--> [Cooling] --cooldown expires--> [Retired] --> archived
```

**Configuration** (`LifecycleConfig`):

| Parameter | Default | Description |
|---|---|---|
| `total_clients` | 5,000 | Total unique clients over the run's lifetime |
| `active_window` | 1,000 | Max concurrent active clients |
| `budget_mean` | 500 | Mean transactions per client (normal distribution) |
| `budget_std` | 167 | Standard deviation (500/3) |
| `budget_min` | 10 | Minimum transactions per client |
| `budget_max` | 1,000 | Maximum transactions per client |
| `cooldown_min` | 10 | Min rows a locked client stays active |
| `cooldown_max` | 50 | Max rows a locked client stays active |

**How it works:**

1. At startup, all client budgets and cooldowns are pre-computed from the seed using Box-Muller transform for the normal distribution. This is deterministic and immutable.
2. The first `active_window` clients are activated.
3. Each row: the pool retires clients whose budget is exhausted (`swap_remove` from the active vec), activates pending clients to fill empty slots, then picks a random active client and generates a transaction.
4. When a client's account gets locked by a chargeback, its budget is replaced with the pre-computed cooldown value. During cooldown, the client continues receiving transactions (all rejected by the engine as `account_locked`). When the cooldown budget hits zero, the client is retired and archived.
5. Graduated/retired clients are archived as lightweight `Account` structs (~40 bytes). Full `ClientState` (with transaction history maps) is only held for active clients, keeping memory bounded regardless of total client count.
6. The stream ends when no active clients remain and no pending clients exist.

**Total rows** are not specified directly -- they're determined by the sum of effective budgets (original budgets minus early retirements from chargebacks). The oracle replays the same lifecycle to compute the exact count.

### Transaction ID Scrambling

Transaction IDs use a bijective 4-round Feistel network permutation on a sequential counter. This maps `1, 2, 3, ...` to non-sequential but unique u32 values like `4017607880, 2150017621, 0547165592, ...`. The Feistel permutation guarantees uniqueness (bijectivity) and determinism. This ensures the engine never accidentally depends on transaction ID ordering.

Client IDs are sequential (0, 1, 2, ...) since the engine routes by client ID value, not ordering.

### Deterministic Stream (`SeededStream`)

Implements `std::io::Read`. Uses `rand::rngs::SmallRng` (xoshiro256++, `rand` 0.8) seeded from the master seed. Each row derives its own sub-RNG via the Knuth multiplicative hash:

```rust
fn row_rng(master_seed: u64, row_index: u64) -> SmallRng {
    let s = master_seed
        .wrapping_add(row_index.wrapping_mul(6_364_136_223_846_793_005))
        .wrapping_add(1_442_695_040_888_963_407);
    SmallRng::seed_from_u64(s)
}
```

This makes row N independently reproducible without replaying rows 0..N-1. Client state is sequential (a withdrawal depends on prior deposits), so `reset_to_row` replays state from the nearest snapshot.

### Fixed-Width Rows (generator only)

The chaos generator emits rows that are exactly 46 bytes each, enabling O(1) seek:

```
{type:<10},{client:07},{tx:010},{amount:015.4}\n
```

`ROW_SIZE = 46`, `HEADER_LEN = 21` (`"type,client,tx,amount\n"`). Row index from byte offset: `(offset - HEADER_LEN) / ROW_SIZE`.

This constraint exists solely within the chaos generator and oracle so they can map the engine's checkpoint byte offset back to a logical row index for state replay. **The engine itself imposes no fixed-width requirement on its input.** It tracks byte positions via `csv_reader.position()` and handles arbitrary-width CSV rows. Any well-formed CSV with the correct header (`type,client,tx,amount`) will be processed correctly regardless of field padding or whitespace.

### State Snapshots

`ClientPool` state is snapshotted every 100,000 rows via `clone_for_snapshot()`, which clones the active clients and lifecycle counters but intentionally drops archived accounts. Archives are append-only and get rebuilt during replay. This keeps snapshot memory bounded to roughly `active_window * per_client_state` rather than growing with total clients processed.

On `reset_to_row(n)`, the stream finds the nearest snapshot at or before row `n` and replays only the remaining rows, capping worst-case replay to 100k rows regardless of file size.

Budget and cooldown vectors use `Arc<Vec<u32>>` so cloning them into snapshots is O(1) (reference count increment, no data copy).

### Edge Case Coverage

The generator uses weighted transaction selection (50% deposit, 49% valid withdrawal, 1% edge case) and forces uncovered edge cases to fire before allowing random selection:

| Edge case | What it tests |
|---|---|
| `OverdraftWithdraw` | Withdrawal exceeding available balance |
| `DisputeDeposit` | Dispute on a valid deposit |
| `ResolveDispute` | Resolve an active dispute |
| `ChargebackDispute` | Chargeback on an active dispute (locks account) |
| `DisputeNonexistent` | Dispute referencing a tx_id that never existed |
| `DisputeAlreadyDisputed` | Duplicate dispute on same transaction |
| `ResolveNonDisputed` | Resolve on a transaction not under dispute |
| `ChargebackNonDisputed` | Chargeback on a transaction not under dispute |
| `TxOnLockedAccount` | Any transaction on a locked account |
| `DisputeWithdrawal` | Dispute on a withdrawal |

`ChargebackDispute` is down-weighted (weight 1 vs 10 for other cases) after initial coverage, because each fire permanently locks a client. An additional hard cap prevents chargebacks when locked clients exceed 5% of total activated clients.

### Oracle

`oracle::run_oracle(seed, config)` creates a `ClientPool` from the seed and lifecycle config, then replays the same PRNG-derived lifecycle transitions and transactions that the stream would generate. It returns the pool (with coverage data) and the total row count. The oracle and the stream share the same `ClientPool` code -- `step_lifecycle()`, `pick_transaction()`, `apply_transaction()` -- so they produce identical outputs by construction.

### `BTreeSet` / `BTreeMap` for Determinism

The oracle's `ClientState` uses `BTreeSet<u32>` for the disputed set and `BTreeMap<u32, Decimal>` for transaction amounts, not `HashSet`/`HashMap`. Functions like `first_disputed()` and `first_undisputed_deposit()` rely on iteration order. `HashMap`/`HashSet` have randomized iteration order (different hash seeds per process), which caused oracle/engine divergence in separate processes. `BTreeSet`/`BTreeMap` guarantee sorted, deterministic iteration.

### Gen Tool

```bash
# Generate CSV to stdout (lifecycle model with 5000 clients, 1000 active)
cargo run --features chaos --bin gen -- --seed 42 --clients 5000 --active 1000

# Generate expected oracle output
cargo run --features chaos --bin gen -- --seed 42 --clients 5000 --oracle

# Show edge case coverage
cargo run --features chaos --bin gen -- --seed 42 --clients 5000 --coverage
```

### Chaos Harness Phases

```bash
cargo run --features chaos --bin chaos --release -- \
  --seed 42 --clients 5000 --active 1000 --kills 5
```

| Phase | What it tests | Kill approach |
|---|---|---|
| A (independent) | Single crash recovery | Clean DB, kill, resume, verify against oracle |
| B (accumulative) | Multi-crash compounding | No DB reset between kills, verify at end |
| C (idempotency) | Deterministic reprocessing | Two clean runs produce identical output |

Kill parameters are randomized per iteration:

| Timing | Delay range | Tests |
|---|---|---|
| Early | 1-50ms | Kill before meaningful progress |
| Mid | 500ms-2s | Kill mid-processing |
| Late | 3-10s | Kill near completion |

| Signal | Behavior |
|---|---|
| SIGTERM | Graceful: cancel token fires, actors drain, writer flushes |
| SIGKILL | Abrupt: no cleanup, rely on SQLite WAL + checkpoint |

Phase A enforces minimum kill counts: 2 early, 2 mid, 1 late, 2 SIGTERM, 2 SIGKILL. The harness aborts if the engine consistently completes before kills fire (20 consecutive misses).

## Project Structure

```
src/
  main.rs                 -- CLI entry point, signal handling, metrics init
  lib.rs                  -- Crate root, write_accounts, module declarations
  types.rs                -- Transaction, Account, WriteCommand, EngineError
  metrics.rs              -- DebuggingRecorder, 30s flush task
  engine/
    mod.rs                -- Engine struct, process() orchestration
    dispatcher.rs         -- CSV reading, actor routing, checkpoint tracking
    actor.rs              -- Per-client state machine, dispute logic
    writer.rs             -- Batched SQLite writes, atomic flush
  storage/
    mod.rs                -- Database open with WAL pragmas
    schema.rs             -- DDL (transactions, accounts, disputes, checkpoint)
    queries.rs            -- Typed query functions
  chaos/                  -- Feature-gated behind "chaos"
    mod.rs
    state.rs              -- ClientPool lifecycle, CoverageTracker, edge cases
    stream.rs             -- SeededStream (impl Read), fixed-width rows
    oracle.rs             -- Deterministic reference implementation
tools/
  gen.rs                  -- CSV generator / oracle CLI binary
  chaos.rs                -- Subprocess chaos harness binary
tests/
  integration.rs          -- Async integration tests
  fixtures/               -- CSV input/expected output pairs
```
