use std::collections::HashMap;

use tokio_util::sync::CancellationToken;
use transactions_processor::Engine;
use transactions_processor::types::Account;

fn parse_expected_accounts(path: &str) -> HashMap<u32, Account> {
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_path(path)
        .unwrap_or_else(|e| panic!("failed to open {path}: {e}"));

    let mut map = HashMap::new();
    for result in reader.deserialize::<Account>() {
        let account = result.unwrap_or_else(|e| panic!("failed to parse row in {path}: {e}"));
        map.insert(account.client, account);
    }
    map
}

fn assert_accounts_match(actual: &HashMap<u32, Account>, expected: &HashMap<u32, Account>) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "account count mismatch: got {}, expected {}",
        actual.len(),
        expected.len()
    );

    for (client_id, expected_account) in expected {
        let actual_account = actual
            .get(client_id)
            .unwrap_or_else(|| panic!("missing account for client {client_id}"));

        assert_eq!(
            actual_account.available, expected_account.available,
            "client {client_id}: available mismatch"
        );
        assert_eq!(
            actual_account.held, expected_account.held,
            "client {client_id}: held mismatch"
        );
        assert_eq!(
            actual_account.total, expected_account.total,
            "client {client_id}: total mismatch"
        );
        assert_eq!(
            actual_account.locked, expected_account.locked,
            "client {client_id}: locked mismatch"
        );
    }
}

async fn run_async_test(csv_path: &str, expected_path: &str) {
    let tmp = tempfile::tempdir().expect("failed to create temp dir");
    let db_path = tmp.path().join("test.db");

    let engine = Engine::new(csv_path.to_string(), db_path.to_str().unwrap().to_string());
    let cancel = CancellationToken::new();
    let actual = engine
        .process(cancel)
        .await
        .unwrap_or_else(|e| panic!("engine.process failed: {e}"));

    let expected = parse_expected_accounts(expected_path);
    assert_accounts_match(&actual, &expected);
}

#[tokio::test]
async fn case_1_basic_deposits_and_withdrawals() {
    run_async_test(
        "tests/fixtures/transactions_1.csv",
        "tests/fixtures/accounts_1.csv",
    )
    .await;
}

#[tokio::test]
async fn case_2_dispute_then_resolve() {
    run_async_test(
        "tests/fixtures/transactions_2.csv",
        "tests/fixtures/accounts_2.csv",
    )
    .await;
}

#[tokio::test]
async fn case_3_dispute_then_chargeback() {
    run_async_test(
        "tests/fixtures/transactions_3.csv",
        "tests/fixtures/accounts_3.csv",
    )
    .await;
}

#[tokio::test]
async fn case_4_error_cases() {
    run_async_test(
        "tests/fixtures/transactions_4.csv",
        "tests/fixtures/accounts_4.csv",
    )
    .await;
}

#[tokio::test]
async fn case_5_locked_account_rejects_subsequent() {
    run_async_test(
        "tests/fixtures/transactions_5.csv",
        "tests/fixtures/accounts_5.csv",
    )
    .await;
}

#[tokio::test]
async fn case_6_dispute_after_withdrawal() {
    run_async_test(
        "tests/fixtures/transactions_6.csv",
        "tests/fixtures/accounts_6.csv",
    )
    .await;
}

#[tokio::test]
async fn case_7_chargeback_after_withdrawal() {
    run_async_test(
        "tests/fixtures/transactions_7.csv",
        "tests/fixtures/accounts_7.csv",
    )
    .await;
}

#[tokio::test]
async fn basic_csv() {
    let tmp = tempfile::tempdir().expect("failed to create temp dir");
    let db_path = tmp.path().join("basic.db");

    let engine = Engine::new(
        "tests/fixtures/basic.csv".to_string(),
        db_path.to_str().unwrap().to_string(),
    );
    let cancel = CancellationToken::new();
    let accounts = engine.process(cancel).await.expect("engine failed");

    let c1 = accounts.get(&1).expect("missing client 1");
    assert_eq!(c1.available, rust_decimal::Decimal::new(70, 1));
    assert_eq!(c1.total, rust_decimal::Decimal::new(70, 1));
    assert!(!c1.locked);

    let c2 = accounts.get(&2).expect("missing client 2");
    assert_eq!(c2.available, rust_decimal::Decimal::new(50, 1));
    assert_eq!(c2.total, rust_decimal::Decimal::new(50, 1));
    assert!(!c2.locked);
}

#[tokio::test]
async fn dispute_lifecycle() {
    let tmp = tempfile::tempdir().expect("failed to create temp dir");
    let db_path = tmp.path().join("lifecycle.db");

    let engine = Engine::new(
        "tests/fixtures/dispute_lifecycle.csv".to_string(),
        db_path.to_str().unwrap().to_string(),
    );
    let cancel = CancellationToken::new();
    let accounts = engine.process(cancel).await.expect("engine failed");

    let c1 = accounts.get(&1).expect("missing client 1");
    assert_eq!(c1.available, rust_decimal::Decimal::new(1500, 1));
    assert!(!c1.locked);

    let c2 = accounts.get(&2).expect("missing client 2");
    assert_eq!(c2.available, rust_decimal::Decimal::ZERO);
    assert!(c2.locked);
}

#[tokio::test]
async fn checkpoint_resume() {
    let tmp = tempfile::tempdir().expect("failed to create temp dir");
    let db_path = tmp.path().join("resume.db");

    let engine = Engine::new(
        "tests/fixtures/transactions_1.csv".to_string(),
        db_path.to_str().unwrap().to_string(),
    );

    let accounts1 = engine
        .process(CancellationToken::new())
        .await
        .expect("first run failed");

    let accounts2 = engine
        .process(CancellationToken::new())
        .await
        .expect("second run (resume) failed");

    assert_eq!(accounts1.len(), accounts2.len());
    for (client_id, a1) in &accounts1 {
        let a2 = accounts2.get(client_id).expect("missing on resume");
        assert_eq!(a1.available, a2.available, "client {client_id} available");
        assert_eq!(a1.held, a2.held, "client {client_id} held");
        assert_eq!(a1.total, a2.total, "client {client_id} total");
        assert_eq!(a1.locked, a2.locked, "client {client_id} locked");
    }
}
