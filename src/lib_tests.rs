use std::collections::{HashMap, HashSet};

use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use crate::engine::actor::{lookup_original_amount, process_actor_transaction};
use crate::storage::{Database, queries, schema};
use crate::types::{
    Account, Accounts, EngineError, Transaction, TransactionId, TransactionType, WriteCommand,
};
use crate::write_accounts;

fn tx(tt: TransactionType, client: u32, id: u32, amount: Decimal) -> Transaction {
    Transaction::new(tt, client, id, amount)
}

struct ActorTestHarness {
    account: Account,
    disputed: HashSet<TransactionId>,
    local_txs: HashMap<TransactionId, Decimal>,
    read_conn: rusqlite::Connection,
    _tmp_dir: tempfile::TempDir,
}

impl ActorTestHarness {
    fn new(client_id: u32) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("test.db");
        let db_path_str = db_path.to_str().unwrap();

        let write_db = Database::open(db_path_str).unwrap();
        schema::init_schema(&write_db.conn).unwrap();

        let read_conn = rusqlite::Connection::open_with_flags(
            db_path_str,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();

        Self {
            account: Account::new(client_id),
            disputed: HashSet::new(),
            local_txs: HashMap::new(),
            read_conn,
            _tmp_dir: tmp,
        }
    }

    fn process(&mut self, t: &Transaction) -> Result<Option<WriteCommand>, EngineError> {
        process_actor_transaction(
            &mut self.account,
            &mut self.disputed,
            &mut self.local_txs,
            t,
            Some(&self.read_conn),
        )
    }

    fn insert_tx_in_db(&self, tx_id: u32, client_id: u32, tx_type: &str, amount: &str) {
        let tmp_path = self._tmp_dir.path().join("test.db");
        let conn = rusqlite::Connection::open(tmp_path).unwrap();
        queries::insert_tx(&conn, tx_id, client_id, tx_type, amount).unwrap();
    }
}

// ===== CSV deserialization (decimal_non_negative) =====

fn deserialize_tx(csv: &str) -> Result<Transaction, csv::Error> {
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_reader(csv.as_bytes());
    reader.deserialize::<Transaction>().next().unwrap()
}

#[test]
fn decimal_empty_string_becomes_zero() {
    let t = deserialize_tx("type,client,tx,amount\ndeposit,1,1,").unwrap();
    assert_eq!(t.amount, Decimal::ZERO);
}

#[test]
fn decimal_valid_positive() {
    let t = deserialize_tx("type,client,tx,amount\ndeposit,1,1,3.50").unwrap();
    assert_eq!(t.amount, dec!(3.50));
}

#[test]
fn decimal_negative_rejected() {
    let result = deserialize_tx("type,client,tx,amount\ndeposit,1,1,-1.0");
    assert!(result.is_err());
}

#[test]
fn decimal_invalid_string_rejected() {
    let result = deserialize_tx("type,client,tx,amount\ndeposit,1,1,abc");
    assert!(result.is_err());
}

// ===== Account =====

#[test]
fn account_new_initializes_zeros() {
    let a = Account::new(42);
    assert_eq!(a.client, 42);
    assert_eq!(a.available, Decimal::ZERO);
    assert_eq!(a.held, Decimal::ZERO);
    assert_eq!(a.total, Decimal::ZERO);
    assert!(!a.locked);
}

#[test]
fn account_update_total() {
    let mut a = Account::new(1);
    a.available = dec!(10);
    a.held = dec!(5);
    a.update_total();
    assert_eq!(a.total, dec!(15));
}

// ===== write_accounts =====

#[test]
fn write_accounts_produces_csv() {
    let mut accts = Accounts::new();
    let mut a = Account::new(1);
    a.available = dec!(10);
    a.update_total();
    accts.insert(1, a);

    let mut buf = Vec::new();
    write_accounts(&accts, &mut buf).unwrap();
    let output = String::from_utf8(buf).unwrap();
    assert!(output.contains("client,available,held,total,locked"));
    assert!(output.contains("1,10,0,10,false"));
}

// ===== lookup_original_amount =====

#[test]
fn lookup_found_in_local_cache() {
    let mut local = HashMap::new();
    local.insert(1u32, dec!(100));
    let result = lookup_original_amount(&local, None, 1, 1);
    assert_eq!(result, Ok(dec!(100)));
}

#[test]
fn lookup_not_found_no_conn() {
    let local = HashMap::new();
    let result = lookup_original_amount(&local, None, 99, 1);
    assert!(matches!(result, Err(EngineError::UnknownTransaction(99))));
}

#[test]
fn lookup_found_in_db() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("test.db");
    let db_path_str = db_path.to_str().unwrap();

    let write_db = Database::open(db_path_str).unwrap();
    schema::init_schema(&write_db.conn).unwrap();
    queries::insert_tx(&write_db.conn, 1, 1, "deposit", "100").unwrap();

    let read_conn = rusqlite::Connection::open_with_flags(
        db_path_str,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();

    let local = HashMap::new();
    let result = lookup_original_amount(&local, Some(&read_conn), 1, 1);
    assert_eq!(result, Ok(dec!(100)));
}

#[test]
fn lookup_wrong_client_in_db() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("test.db");
    let db_path_str = db_path.to_str().unwrap();

    let write_db = Database::open(db_path_str).unwrap();
    schema::init_schema(&write_db.conn).unwrap();
    queries::insert_tx(&write_db.conn, 1, 1, "deposit", "100").unwrap();

    let read_conn = rusqlite::Connection::open_with_flags(
        db_path_str,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();

    let local = HashMap::new();
    let result = lookup_original_amount(&local, Some(&read_conn), 1, 2);
    assert!(matches!(result, Err(EngineError::ClientMismatch(1))));
}

#[test]
fn lookup_not_found_in_db() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("test.db");
    let db_path_str = db_path.to_str().unwrap();

    let write_db = Database::open(db_path_str).unwrap();
    schema::init_schema(&write_db.conn).unwrap();

    let read_conn = rusqlite::Connection::open_with_flags(
        db_path_str,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();

    let local = HashMap::new();
    let result = lookup_original_amount(&local, Some(&read_conn), 99, 1);
    assert!(matches!(result, Err(EngineError::UnknownTransaction(99))));
}

// ===== process_actor_transaction: Deposit =====

#[test]
fn deposit_increases_available() {
    let mut h = ActorTestHarness::new(1);
    let result = h.process(&tx(TransactionType::Deposit, 1, 1, dec!(50)));
    assert!(result.is_ok());
    assert!(result.unwrap().is_some());
    assert_eq!(h.account.available, dec!(50));
    assert_eq!(h.account.total, dec!(50));
}

// ===== process_actor_transaction: Withdrawal =====

#[test]
fn withdrawal_success() {
    let mut h = ActorTestHarness::new(1);
    h.process(&tx(TransactionType::Deposit, 1, 1, dec!(100)))
        .unwrap();
    let result = h.process(&tx(TransactionType::Withdrawal, 1, 2, dec!(40)));
    assert!(result.is_ok());
    assert_eq!(h.account.available, dec!(60));
    assert_eq!(h.account.total, dec!(60));
}

#[test]
fn withdrawal_insufficient_funds() {
    let mut h = ActorTestHarness::new(1);
    h.process(&tx(TransactionType::Deposit, 1, 1, dec!(10)))
        .unwrap();
    let result = h.process(&tx(TransactionType::Withdrawal, 1, 2, dec!(50)));
    assert!(matches!(result, Err(EngineError::InsufficientFunds)));
    assert_eq!(h.account.available, dec!(10));
}

// ===== process_actor_transaction: Dispute =====

#[test]
fn dispute_success() {
    let mut h = ActorTestHarness::new(1);
    h.process(&tx(TransactionType::Deposit, 1, 1, dec!(100)))
        .unwrap();
    let result = h.process(&tx(TransactionType::Dispute, 1, 1, Decimal::ZERO));
    assert!(result.is_ok());
    assert_eq!(h.account.available, Decimal::ZERO);
    assert_eq!(h.account.held, dec!(100));
    assert_eq!(h.account.total, dec!(100));
    assert!(h.disputed.contains(&1));
}

#[test]
fn dispute_already_disputed() {
    let mut h = ActorTestHarness::new(1);
    h.process(&tx(TransactionType::Deposit, 1, 1, dec!(100)))
        .unwrap();
    h.process(&tx(TransactionType::Dispute, 1, 1, Decimal::ZERO))
        .unwrap();
    let result = h.process(&tx(TransactionType::Dispute, 1, 1, Decimal::ZERO));
    assert!(matches!(result, Err(EngineError::DuplicateDispute(1))));
    assert_eq!(h.account.held, dec!(100));
}

#[test]
fn dispute_tx_not_found() {
    let mut h = ActorTestHarness::new(1);
    h.process(&tx(TransactionType::Deposit, 1, 1, dec!(100)))
        .unwrap();
    let result = h.process(&tx(TransactionType::Dispute, 1, 99, Decimal::ZERO));
    assert!(matches!(result, Err(EngineError::UnknownTransaction(99))));
    assert_eq!(h.account.available, dec!(100));
    assert_eq!(h.account.held, Decimal::ZERO);
}

#[test]
fn dispute_wrong_client() {
    let mut h = ActorTestHarness::new(2);
    h.process(&tx(TransactionType::Deposit, 2, 2, dec!(50)))
        .unwrap();
    h.insert_tx_in_db(1, 1, "deposit", "100");
    let result = h.process(&tx(TransactionType::Dispute, 2, 1, Decimal::ZERO));
    assert!(matches!(result, Err(EngineError::ClientMismatch(1))));
    assert_eq!(h.account.held, Decimal::ZERO);
}

#[test]
fn dispute_succeeds_even_when_available_goes_negative() {
    let mut h = ActorTestHarness::new(1);
    h.process(&tx(TransactionType::Deposit, 1, 1, dec!(100)))
        .unwrap();
    h.process(&tx(TransactionType::Withdrawal, 1, 2, dec!(90)))
        .unwrap();
    let result = h.process(&tx(TransactionType::Dispute, 1, 1, Decimal::ZERO));
    assert!(result.is_ok());
    assert_eq!(h.account.available, dec!(-90));
    assert_eq!(h.account.held, dec!(100));
    assert_eq!(h.account.total, dec!(10));
    assert!(h.disputed.contains(&1));
}

// ===== process_actor_transaction: Resolve =====

#[test]
fn resolve_success() {
    let mut h = ActorTestHarness::new(1);
    h.process(&tx(TransactionType::Deposit, 1, 1, dec!(100)))
        .unwrap();
    h.process(&tx(TransactionType::Dispute, 1, 1, Decimal::ZERO))
        .unwrap();
    let result = h.process(&tx(TransactionType::Resolve, 1, 1, Decimal::ZERO));
    assert!(result.is_ok());
    assert_eq!(h.account.available, dec!(100));
    assert_eq!(h.account.held, Decimal::ZERO);
    assert!(!h.disputed.contains(&1));
}

#[test]
fn resolve_not_disputed() {
    let mut h = ActorTestHarness::new(1);
    h.process(&tx(TransactionType::Deposit, 1, 1, dec!(100)))
        .unwrap();
    let result = h.process(&tx(TransactionType::Resolve, 1, 1, Decimal::ZERO));
    assert!(matches!(
        result,
        Err(EngineError::TransactionNotDisputed(1))
    ));
    assert_eq!(h.account.available, dec!(100));
}

#[test]
fn dispute_after_partial_withdrawal_then_resolve() {
    let mut h = ActorTestHarness::new(1);
    h.process(&tx(TransactionType::Deposit, 1, 1, dec!(100)))
        .unwrap();
    h.process(&tx(TransactionType::Withdrawal, 1, 2, dec!(60)))
        .unwrap();
    h.process(&tx(TransactionType::Dispute, 1, 1, Decimal::ZERO))
        .unwrap();
    assert_eq!(h.account.available, dec!(-60));
    assert_eq!(h.account.held, dec!(100));
    assert_eq!(h.account.total, dec!(40));

    h.process(&tx(TransactionType::Resolve, 1, 1, Decimal::ZERO))
        .unwrap();
    assert_eq!(h.account.available, dec!(40));
    assert_eq!(h.account.held, Decimal::ZERO);
    assert_eq!(h.account.total, dec!(40));
}

// ===== process_actor_transaction: Chargeback =====

#[test]
fn chargeback_success() {
    let mut h = ActorTestHarness::new(1);
    h.process(&tx(TransactionType::Deposit, 1, 1, dec!(100)))
        .unwrap();
    h.process(&tx(TransactionType::Dispute, 1, 1, Decimal::ZERO))
        .unwrap();
    let result = h.process(&tx(TransactionType::Chargeback, 1, 1, Decimal::ZERO));
    assert!(result.is_ok());
    assert_eq!(h.account.held, Decimal::ZERO);
    assert!(h.account.locked);
    assert!(!h.disputed.contains(&1));
}

#[test]
fn chargeback_not_disputed() {
    let mut h = ActorTestHarness::new(1);
    h.process(&tx(TransactionType::Deposit, 1, 1, dec!(100)))
        .unwrap();
    let result = h.process(&tx(TransactionType::Chargeback, 1, 1, Decimal::ZERO));
    assert!(matches!(
        result,
        Err(EngineError::TransactionNotDisputed(1))
    ));
    assert!(!h.account.locked);
}

// ===== process_actor_transaction: Locked account =====

#[test]
fn locked_account_rejects_all() {
    let mut h = ActorTestHarness::new(1);
    h.process(&tx(TransactionType::Deposit, 1, 1, dec!(100)))
        .unwrap();
    h.process(&tx(TransactionType::Dispute, 1, 1, Decimal::ZERO))
        .unwrap();
    h.process(&tx(TransactionType::Chargeback, 1, 1, Decimal::ZERO))
        .unwrap();

    let before = h.account.available;
    let result = h.process(&tx(TransactionType::Deposit, 1, 5, dec!(200)));
    assert!(matches!(result, Err(EngineError::AccountLocked)));
    assert_eq!(h.account.available, before);
}

// ===== Storage queries =====

#[test]
fn storage_insert_and_get_tx() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::open(tmp.path().join("t.db").to_str().unwrap()).unwrap();
    schema::init_schema(&db.conn).unwrap();

    queries::insert_tx(&db.conn, 1, 1, "deposit", "100.5").unwrap();
    let result = queries::get_tx_by_id(&db.conn, 1).unwrap();
    assert!(result.is_some());
    let (client, tx_type, amount) = result.unwrap();
    assert_eq!(client, 1);
    assert_eq!(tx_type, "deposit");
    assert_eq!(amount, "100.5");
}

#[test]
fn storage_get_tx_not_found() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::open(tmp.path().join("t.db").to_str().unwrap()).unwrap();
    schema::init_schema(&db.conn).unwrap();

    let result = queries::get_tx_by_id(&db.conn, 999).unwrap();
    assert!(result.is_none());
}

#[test]
fn storage_insert_tx_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::open(tmp.path().join("t.db").to_str().unwrap()).unwrap();
    schema::init_schema(&db.conn).unwrap();

    queries::insert_tx(&db.conn, 1, 1, "deposit", "100").unwrap();
    queries::insert_tx(&db.conn, 1, 1, "deposit", "100").unwrap();
    let result = queries::get_tx_by_id(&db.conn, 1).unwrap();
    assert!(result.is_some());
}

#[test]
fn storage_upsert_and_get_accounts() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::open(tmp.path().join("t.db").to_str().unwrap()).unwrap();
    schema::init_schema(&db.conn).unwrap();

    let mut a = Account::new(1);
    a.available = dec!(50);
    a.held = dec!(10);
    a.update_total();
    queries::upsert_account(&db.conn, &a).unwrap();

    let accounts = queries::get_all_accounts(&db.conn).unwrap();
    assert_eq!(accounts.len(), 1);
    let loaded = &accounts[&1];
    assert_eq!(loaded.available, dec!(50));
    assert_eq!(loaded.held, dec!(10));
    assert_eq!(loaded.total, dec!(60));
    assert!(!loaded.locked);
}

#[test]
fn storage_upsert_account_updates_existing() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::open(tmp.path().join("t.db").to_str().unwrap()).unwrap();
    schema::init_schema(&db.conn).unwrap();

    let mut a = Account::new(1);
    a.available = dec!(50);
    a.update_total();
    queries::upsert_account(&db.conn, &a).unwrap();

    a.available = dec!(100);
    a.update_total();
    queries::upsert_account(&db.conn, &a).unwrap();

    let accounts = queries::get_all_accounts(&db.conn).unwrap();
    assert_eq!(accounts[&1].available, dec!(100));
}

#[test]
fn storage_checkpoint_default_zero() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::open(tmp.path().join("t.db").to_str().unwrap()).unwrap();
    schema::init_schema(&db.conn).unwrap();

    let cp = queries::get_checkpoint(&db.conn).unwrap();
    assert_eq!(cp, 0);
}

#[test]
fn storage_write_and_read_checkpoint() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::open(tmp.path().join("t.db").to_str().unwrap()).unwrap();
    schema::init_schema(&db.conn).unwrap();

    queries::write_checkpoint(&db.conn, 42).unwrap();
    let cp = queries::get_checkpoint(&db.conn).unwrap();
    assert_eq!(cp, 42);
}

// ===== Engine construction =====

#[test]
fn engine_new_constructs() {
    let engine = crate::Engine::new("path.csv".into(), "state.db".into());
    assert_eq!(engine.csv_path, "path.csv");
    assert_eq!(engine.db_path, "state.db");
}
