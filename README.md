# Payments Engine

A production-grade Rust payments engine that reads a CSV file of financial transactions,
processes them sequentially, and outputs a snapshot of all client account balances to stdout.

The engine uses an async actor model for concurrency, SQLite for durable transaction storage,
and byte-offset checkpointing for crash-safe resumability.

## Building and Running

```bash
cargo build --release
cargo run --release -- transactions.csv > accounts.csv
```

### CLI Options

| Argument | Description |
|---|---|
| `<transactions.csv>` | Path to the input CSV file (required, positional) |
| `--db-path <path>` | Path to the SQLite database file (default: `./engine_state.db`) |

The database path can also be set via the `ENGINE_DB_PATH` environment variable.

### Logging

All diagnostic output goes to stderr. Control verbosity with the `RUST_LOG` environment variable:

```bash
RUST_LOG=debug cargo run -- transactions.csv > accounts.csv
```

## Architecture

The engine uses a **per-client actor model** over Tokio with a **dedicated SQLite writer task**:

```
CSV File
   |
   v
[Dispatcher Task]  -- reads rows, routes by client_id
   |                     |
   |              [client_01 actor] --+
   |              [client_02 actor] --+--> [SQLite Writer Task] --> SQLite DB
   |              [client_N  actor] --+       (batched inserts)
   |
   +--- on complete: collect all Account states --> write CSV to stdout
```

### Components

- **Dispatcher** (`engine/dispatcher.rs`): Reads CSV rows one at a time, deserializes each
  transaction, and routes it to the appropriate client actor via a bounded `mpsc` channel.
  Spawns actors lazily on first message per client. Handles byte-offset tracking for
  checkpoint resumability.

- **Per-Client Actor** (`engine/actor.rs`): Each client gets a dedicated Tokio task that owns
  the client's `Account` state and a local `HashSet` of disputed transaction IDs. Processes
  messages in strict arrival order. Caches deposit/withdrawal amounts locally; falls back to
  SQLite for dispute lookups on resumed transactions.

- **SQLite Writer** (`engine/writer.rs`): A single task that owns the `rusqlite::Connection`
  and receives `WriteCommand` variants over a bounded channel. Batches up to 64 transaction
  inserts into one SQLite transaction for throughput. Flushes immediately on account upserts.

- **Storage** (`storage/`): Database setup with WAL mode, schema initialization, and typed
  query functions. All monetary values stored as TEXT to preserve `rust_decimal::Decimal`
  precision.

- **Metrics** (`metrics.rs`): Uses the `metrics` crate facade with a `DebuggingRecorder` for
  logging-only mode. A background task logs metric snapshots every 30 seconds at INFO level.

## Assumptions

1. **Dispute on withdrawals**: Withdrawals can be disputed. The same hold/release logic
   applies. A disputed withdrawal locks the equivalent amount as "held" -- if available funds
   dropped below the withdrawal amount since it executed, the dispute is silently ignored.

2. **Double-dispute**: Attempting to dispute an already-disputed transaction is silently
   ignored.

3. **Dispute of a non-deposit/withdrawal**: Only deposits and withdrawals can be disputed.
   Attempts to dispute a dispute/resolve/chargeback row ID are silently ignored (they are
   never stored in the transaction history).

4. **Locked account behavior**: Once locked, an account never processes any further
   transaction of any type, including disputes referencing transactions that pre-date the
   chargeback.

5. **Transaction ID uniqueness**: Globally unique -- the same `tx` ID will never appear twice
   as a deposit or withdrawal. If it does, the duplicate is silently skipped via
   `INSERT OR IGNORE`.

6. **Byte-offset seeking**: When resuming from a checkpoint, the CSV header row has already
   been processed and is not re-read. The reader seeks directly to the data position.

7. **SQLite file location**: Defaults to `./engine_state.db` in the current working directory.
   Can be overridden via `--db-path` CLI flag or `ENGINE_DB_PATH` environment variable.

## Precision

All monetary arithmetic uses `rust_decimal::Decimal` (128-bit decimal floating point) instead
of `f32`/`f64`. This eliminates the representation errors inherent in binary floating point
(e.g., `0.1 + 0.2 != 0.3`) that are unacceptable in financial systems. Values support up to
4 decimal places. In SQLite, amounts are stored as TEXT strings to preserve exact precision
across serialization boundaries.

## Metrics

The following counters are emitted via the `metrics` crate:

| Counter | Labels | Description |
|---|---|---|
| `transactions_processed_total` | `type` | Successfully processed transactions by type |
| `transactions_failed_total` | `reason` | Failed/skipped transactions by reason |
| `disputes_opened_total` | -- | Disputes successfully opened |
| `disputes_resolved_total` | -- | Disputes resolved in client's favour |
| `chargebacks_total` | -- | Chargebacks executed |
| `accounts_locked_total` | -- | Accounts permanently locked |
| `accounts_created_total` | -- | New client accounts created |

Metrics are logged to stderr every 30 seconds at INFO level via a background flush task using
`metrics_util::debugging::DebuggingRecorder`. The recorder is lock-free; counter increments
on the hot path incur no blocking overhead.

## Resumability

The engine uses **byte-offset checkpointing** for crash-safe resumability:

1. After each actor shuts down, it sends its final account state and the CSV byte offset to
   the writer task.
2. The writer atomically persists the account state and checkpoint offset in a single SQLite
   transaction. If the process crashes between these writes, the checkpoint stays stale.
3. On restart, the engine reads the checkpoint offset from SQLite, seeks the CSV file to that
   position, and resumes processing. Transactions before the checkpoint are already in SQLite;
   `INSERT OR IGNORE` makes re-processing idempotent.
4. Account state is loaded from SQLite on startup so actors begin with the correct balances
   from previous runs.

This design ensures that no transaction is lost or double-counted across crashes, at the cost
of potentially re-dispatching a small tail of transactions that were dispatched but not yet
checkpointed.

## Testing

```bash
cargo test
```

### Test Structure

- **Unit tests** (`src/libs_tests.rs`, 31 tests): Cover all transaction types, edge cases
  (insufficient funds, locked accounts, double disputes, wrong client), CSV parsing/writing,
  and the `decimal_non_negative` deserializer.

- **Sync integration tests** (5 tests): End-to-end tests using fixture CSV files against the
  synchronous `process_csv` path.

- **Async integration tests** (8 tests): End-to-end tests against the async actor-based
  engine, including:
  - All 5 fixture-based test cases mirrored from sync tests
  - `basic.csv`: deposit + withdrawal with insufficient funds
  - `dispute_lifecycle.csv`: dispute/resolve + dispute/chargeback lifecycle
  - Checkpoint resume: verifies that running the engine twice produces identical results

### Test Fixtures

Located in `tests/fixtures/`:

| File | Tests |
|---|---|
| `transactions_1.csv` / `accounts_1.csv` | Basic deposits and withdrawals |
| `transactions_2.csv` / `accounts_2.csv` | Dispute then resolve |
| `transactions_3.csv` / `accounts_3.csv` | Dispute then chargeback |
| `transactions_4.csv` / `accounts_4.csv` | Error cases (bad types, wrong client disputes) |
| `transactions_5.csv` / `accounts_5.csv` | Locked account rejects subsequent transactions |
| `basic.csv` | Deposit + failed withdrawal (insufficient funds) |
| `dispute_lifecycle.csv` | Full dispute/resolve and dispute/chargeback lifecycle |
