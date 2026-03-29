use std::collections::HashMap;
use transactions_processor::process_csv;
use transactions_processor::types::Account;

fn parse_expected_accounts(path: &str) -> HashMap<u16, Account> {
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

fn assert_accounts_match(actual: &HashMap<u16, Account>, expected: &HashMap<u16, Account>) {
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

fn run_test_case(n: usize) {
    let tx_path = format!("tests/fixtures/transactions_{n}.csv");
    let acct_path = format!("tests/fixtures/accounts_{n}.csv");

    let actual =
        process_csv(&tx_path).unwrap_or_else(|e| panic!("process_csv failed for {tx_path}: {e}"));
    let expected = parse_expected_accounts(&acct_path);

    assert_accounts_match(&actual, &expected);
}

#[test]
fn test_case_1_basic_deposits_and_withdrawals() {
    run_test_case(1);
}

#[test]
fn test_case_2_dispute_then_resolve() {
    run_test_case(2);
}

#[test]
fn test_case_3_dispute_then_chargeback() {
    run_test_case(3);
}

#[test]
fn test_case_4_error_cases() {
    run_test_case(4);
}

#[test]
fn test_case_5_locked_account_rejects_subsequent() {
    run_test_case(5);
}
