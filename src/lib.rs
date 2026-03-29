pub mod types;

use rust_decimal::Decimal;
use tracing::{Level, event};

use crate::types::{Account, Accounts, Disputed, Transaction, TransactionType, Transactions};

pub fn find_original_amount(transactions: &Transactions, tx: &Transaction) -> Option<Decimal> {
    match transactions.get(&tx.transaction_id) {
        Some(original) if original.client_id == tx.client_id => Some(original.amount),
        Some(_) => {
            event!(
                Level::ERROR,
                tx_id = tx.transaction_id,
                client = tx.client_id,
                "transaction does not belong to this client"
            );
            None
        }
        None => {
            event!(
                Level::ERROR,
                tx_id = tx.transaction_id,
                "referenced transaction does not exist"
            );
            None
        }
    }
}

pub fn process_transaction(
    accounts: &mut Accounts,
    transactions: &mut Transactions,
    disputed: &mut Disputed,
    tx: &Transaction,
) {
    let account = accounts
        .entry(tx.client_id)
        .or_insert_with(|| Account::new(tx.client_id));

    if account.locked {
        event!(
            Level::ERROR,
            client = tx.client_id,
            "trying to modify a locked account"
        );
        return;
    }

    match tx.transaction_type {
        TransactionType::Deposit => {
            account.available += tx.amount;
            account.update_total();
            transactions.insert(tx.transaction_id, tx.clone());
        }
        TransactionType::Withdrawal => {
            if account.available >= tx.amount {
                account.available -= tx.amount;
                account.update_total();
                transactions.insert(tx.transaction_id, tx.clone());
            } else {
                event!(
                    Level::ERROR,
                    tx_id = tx.transaction_id,
                    "insufficient funds for withdrawal"
                );
            }
        }
        TransactionType::Dispute => {
            if disputed.contains(&tx.transaction_id) {
                event!(
                    Level::ERROR,
                    tx_id = tx.transaction_id,
                    "transaction is already under dispute"
                );
                return;
            }
            let Some(amount) = find_original_amount(transactions, tx) else {
                return;
            };
            if account.available >= amount {
                account.available -= amount;
                account.held += amount;
                account.update_total();
                disputed.insert(tx.transaction_id);
            } else {
                event!(
                    Level::ERROR,
                    tx_id = tx.transaction_id,
                    "insufficient available funds to dispute"
                );
            }
        }
        TransactionType::Resolve => {
            if !disputed.contains(&tx.transaction_id) {
                event!(
                    Level::ERROR,
                    tx_id = tx.transaction_id,
                    "transaction is not under dispute"
                );
                return;
            }
            let Some(amount) = find_original_amount(transactions, tx) else {
                return;
            };
            if account.held >= amount {
                account.held -= amount;
                account.available += amount;
                account.update_total();
                disputed.remove(&tx.transaction_id);
            } else {
                event!(
                    Level::ERROR,
                    tx_id = tx.transaction_id,
                    "insufficient held funds to resolve"
                );
            }
        }
        TransactionType::Chargeback => {
            if !disputed.contains(&tx.transaction_id) {
                event!(
                    Level::ERROR,
                    tx_id = tx.transaction_id,
                    "transaction is not under dispute"
                );
                return;
            }
            let Some(amount) = find_original_amount(transactions, tx) else {
                return;
            };
            if account.held >= amount {
                account.held -= amount;
                account.update_total();
            }
            disputed.remove(&tx.transaction_id);
            account.locked = true;
        }
    }
}

pub fn process_csv(path: &str) -> Result<Accounts, Box<dyn std::error::Error>> {
    event!(Level::INFO, path, "processing transactions from CSV");

    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_path(path)?;

    let mut accounts: Accounts = Accounts::new();
    let mut transactions: Transactions = Transactions::new();
    let mut disputed: Disputed = Disputed::new();

    for (i, result) in reader.deserialize::<Transaction>().enumerate() {
        match result {
            Ok(tx) => {
                event!(Level::DEBUG,
                    row = i + 1,
                    tx_id = tx.transaction_id,
                    client = tx.client_id,
                    ?tx.transaction_type,
                    %tx.amount,
                    "parsed transaction"
                );
                process_transaction(&mut accounts, &mut transactions, &mut disputed, &tx);
            }
            Err(err) => {
                event!(Level::WARN, row = i + 1, %err, "skipping invalid row");
            }
        }
    }

    event!(Level::INFO, count = accounts.len(), "finished processing");
    Ok(accounts)
}

pub fn write_accounts<W: std::io::Write>(
    accounts: &Accounts,
    writer: W,
) -> Result<(), Box<dyn std::error::Error>> {
    let count = accounts.len();
    event!(Level::INFO, count, "writing account summaries");

    let mut csv_writer = csv::Writer::from_writer(writer);
    for account in accounts.values() {
        csv_writer.serialize(account)?;
    }
    csv_writer.flush()?;

    event!(Level::INFO, count, "finished writing accounts");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;
    use std::sync::Once;

    static INIT_TRACING: Once = Once::new();

    fn init_tracing() {
        INIT_TRACING.call_once(|| {
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::DEBUG)
                .with_test_writer()
                .try_init()
                .ok();
        });
    }

    fn tx(tt: TransactionType, client: u16, id: u32, amount: Decimal) -> Transaction {
        Transaction {
            transaction_type: tt,
            client_id: client,
            transaction_id: id,
            amount,
        }
    }

    fn new_state() -> (Accounts, Transactions, Disputed) {
        (Accounts::new(), Transactions::new(), Disputed::new())
    }

    // -- decimal_non_negative (tested via CSV deserialization) --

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

    // -- Account --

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

    // -- find_original_amount --

    #[test]
    fn find_original_found_matching_client() {
        let (_, mut txs, _) = new_state();
        txs.insert(1, tx(TransactionType::Deposit, 1, 1, dec!(100)));
        let dispute = tx(TransactionType::Dispute, 1, 1, Decimal::ZERO);
        assert_eq!(find_original_amount(&txs, &dispute), Some(dec!(100)));
    }

    #[test]
    fn find_original_wrong_client() {
        let (_, mut txs, _) = new_state();
        txs.insert(1, tx(TransactionType::Deposit, 1, 1, dec!(100)));
        let dispute = tx(TransactionType::Dispute, 2, 1, Decimal::ZERO);
        assert_eq!(find_original_amount(&txs, &dispute), None);
    }

    #[test]
    fn find_original_not_found() {
        let (_, txs, _) = new_state();
        let dispute = tx(TransactionType::Dispute, 1, 99, Decimal::ZERO);
        assert_eq!(find_original_amount(&txs, &dispute), None);
    }

    // -- process_transaction: Deposit --

    #[test]
    fn deposit_increases_available() {
        let (mut accts, mut txs, mut disp) = new_state();
        let t = tx(TransactionType::Deposit, 1, 1, dec!(50));
        process_transaction(&mut accts, &mut txs, &mut disp, &t);

        let a = &accts[&1];
        assert_eq!(a.available, dec!(50));
        assert_eq!(a.total, dec!(50));
        assert!(txs.contains_key(&1));
    }

    // -- process_transaction: Withdrawal --

    #[test]
    fn withdrawal_success() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Withdrawal, 1, 2, dec!(40)),
        );

        let a = &accts[&1];
        assert_eq!(a.available, dec!(60));
        assert_eq!(a.total, dec!(60));
    }

    #[test]
    fn withdrawal_insufficient_funds() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(10)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Withdrawal, 1, 2, dec!(50)),
        );

        let a = &accts[&1];
        assert_eq!(a.available, dec!(10));
        assert!(!txs.contains_key(&2));
    }

    // -- process_transaction: Dispute --

    #[test]
    fn dispute_success() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Dispute, 1, 1, Decimal::ZERO),
        );

        let a = &accts[&1];
        assert_eq!(a.available, Decimal::ZERO);
        assert_eq!(a.held, dec!(100));
        assert_eq!(a.total, dec!(100));
        assert!(disp.contains(&1));
    }

    #[test]
    fn dispute_already_disputed() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Dispute, 1, 1, Decimal::ZERO),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Dispute, 1, 1, Decimal::ZERO),
        );

        let a = &accts[&1];
        assert_eq!(a.held, dec!(100));
    }

    #[test]
    fn dispute_tx_not_found() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Dispute, 1, 99, Decimal::ZERO),
        );

        let a = &accts[&1];
        assert_eq!(a.available, dec!(100));
        assert_eq!(a.held, Decimal::ZERO);
    }

    #[test]
    fn dispute_wrong_client() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 2, 2, dec!(50)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Dispute, 2, 1, Decimal::ZERO),
        );

        assert_eq!(accts[&1].available, dec!(100));
        assert_eq!(accts[&2].held, Decimal::ZERO);
    }

    #[test]
    fn dispute_insufficient_available() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Withdrawal, 1, 2, dec!(90)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Dispute, 1, 1, Decimal::ZERO),
        );

        let a = &accts[&1];
        assert_eq!(a.available, dec!(10));
        assert_eq!(a.held, Decimal::ZERO);
        assert!(!disp.contains(&1));
    }

    // -- process_transaction: Resolve --

    #[test]
    fn resolve_success() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Dispute, 1, 1, Decimal::ZERO),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Resolve, 1, 1, Decimal::ZERO),
        );

        let a = &accts[&1];
        assert_eq!(a.available, dec!(100));
        assert_eq!(a.held, Decimal::ZERO);
        assert!(!disp.contains(&1));
    }

    #[test]
    fn resolve_not_disputed() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Resolve, 1, 1, Decimal::ZERO),
        );

        assert_eq!(accts[&1].available, dec!(100));
    }

    #[test]
    fn resolve_tx_not_found() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Dispute, 1, 1, Decimal::ZERO),
        );
        txs.remove(&1);
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Resolve, 1, 1, Decimal::ZERO),
        );

        assert!(disp.contains(&1));
    }

    #[test]
    fn resolve_wrong_client() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Dispute, 1, 1, Decimal::ZERO),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 2, 2, dec!(50)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Resolve, 2, 1, Decimal::ZERO),
        );

        assert!(disp.contains(&1));
    }

    #[test]
    fn resolve_insufficient_held() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Dispute, 1, 1, Decimal::ZERO),
        );
        accts.get_mut(&1).unwrap().held = dec!(0);
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Resolve, 1, 1, Decimal::ZERO),
        );

        assert!(disp.contains(&1));
    }

    // -- process_transaction: Chargeback --

    #[test]
    fn chargeback_success() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Dispute, 1, 1, Decimal::ZERO),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Chargeback, 1, 1, Decimal::ZERO),
        );

        let a = &accts[&1];
        assert_eq!(a.held, Decimal::ZERO);
        assert!(a.locked);
        assert!(!disp.contains(&1));
    }

    #[test]
    fn chargeback_not_disputed() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Chargeback, 1, 1, Decimal::ZERO),
        );

        assert!(!accts[&1].locked);
    }

    #[test]
    fn chargeback_tx_not_found() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Dispute, 1, 1, Decimal::ZERO),
        );
        txs.remove(&1);
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Chargeback, 1, 1, Decimal::ZERO),
        );

        assert!(!accts[&1].locked);
    }

    #[test]
    fn chargeback_wrong_client() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Dispute, 1, 1, Decimal::ZERO),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 2, 2, dec!(50)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Chargeback, 2, 1, Decimal::ZERO),
        );

        assert!(!accts[&2].locked);
        assert!(disp.contains(&1));
    }

    // -- process_transaction: Locked account --

    #[test]
    fn locked_account_rejects_all() {
        let (mut accts, mut txs, mut disp) = new_state();
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 1, dec!(100)),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Dispute, 1, 1, Decimal::ZERO),
        );
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Chargeback, 1, 1, Decimal::ZERO),
        );

        let before = accts[&1].available;
        process_transaction(
            &mut accts,
            &mut txs,
            &mut disp,
            &tx(TransactionType::Deposit, 1, 5, dec!(200)),
        );
        assert_eq!(accts[&1].available, before);
    }

    // -- process_csv --

    #[test]
    fn process_csv_valid_file() {
        init_tracing();
        let dir = std::env::temp_dir();
        let path = dir.join("test_process_csv.csv");
        std::fs::write(
            &path,
            "type,client,tx,amount\ndeposit,1,1,100\nwithdrawal,1,2,30\n",
        )
        .unwrap();
        let accounts = process_csv(path.to_str().unwrap()).unwrap();
        assert_eq!(accounts[&1].available, dec!(70));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn process_csv_invalid_file() {
        let result = process_csv("/nonexistent/path.csv");
        assert!(result.is_err());
    }

    #[test]
    fn process_csv_skips_invalid_rows() {
        init_tracing();
        let dir = std::env::temp_dir();
        let path = dir.join("test_process_csv_invalid.csv");
        std::fs::write(
            &path,
            "type,client,tx,amount\ndeposit,1,1,100\nbadtype,1,2,50\ndeposit,1,3,20\n",
        )
        .unwrap();
        let accounts = process_csv(path.to_str().unwrap()).unwrap();
        assert_eq!(accounts[&1].available, dec!(120));
        std::fs::remove_file(&path).ok();
    }

    // -- write_accounts --

    #[test]
    fn write_accounts_produces_csv() {
        init_tracing();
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
}
