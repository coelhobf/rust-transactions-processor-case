use std::env;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::time::Duration;

use rand::rngs::SmallRng;
use rand::{Rng, SeedableRng};

use transactions_processor::chaos::{
    oracle,
    state::LifecycleConfig,
    stream::{SeededStream, HEADER_LEN, ROW_SIZE},
};
use transactions_processor::types::Account;

#[tokio::main]
async fn main() {
    let cfg = parse_args();
    run_chaos(cfg).await;
}

// ---------------------------------------------------------------------------
// Config & types
// ---------------------------------------------------------------------------

struct ChaosConfig {
    seed: u64,
    lifecycle: LifecycleConfig,
    kills: u32,
    engine: PathBuf,
}

#[derive(Debug, Clone, Copy)]
enum KillTiming {
    Early,
    Mid,
    Late,
}

#[derive(Debug, Clone, Copy)]
enum KillSignal {
    Term,
    Kill,
}

struct KillCounts {
    early: u32,
    mid: u32,
    late: u32,
    sigterm: u32,
    sigkill: u32,
}

impl KillCounts {
    fn new() -> Self {
        Self {
            early: 0,
            mid: 0,
            late: 0,
            sigterm: 0,
            sigkill: 0,
        }
    }

    fn minimums_met(&self) -> bool {
        self.early >= 2
            && self.mid >= 2
            && self.late >= 1
            && self.sigterm >= 2
            && self.sigkill >= 2
    }

    fn record(&mut self, timing: KillTiming, signal: KillSignal) {
        match timing {
            KillTiming::Early => self.early += 1,
            KillTiming::Mid => self.mid += 1,
            KillTiming::Late => self.late += 1,
        }
        match signal {
            KillSignal::Term => self.sigterm += 1,
            KillSignal::Kill => self.sigkill += 1,
        }
    }

    #[allow(dead_code)]
    fn total(&self) -> u32 {
        self.early + self.mid + self.late
    }
}

fn random_kill_params(rng: &mut SmallRng) -> (KillTiming, KillSignal, Duration) {
    let timing = match rng.gen_range(0u32..3) {
        0 => KillTiming::Early,
        1 => KillTiming::Mid,
        _ => KillTiming::Late,
    };
    let sig = if rng.gen_range(0u32..2) == 0 {
        KillSignal::Term
    } else {
        KillSignal::Kill
    };
    let delay = match timing {
        KillTiming::Early => Duration::from_millis(rng.gen_range(1..=50)),
        KillTiming::Mid => Duration::from_millis(rng.gen_range(500..=2000)),
        KillTiming::Late => Duration::from_millis(rng.gen_range(3000..=10000)),
    };
    (timing, sig, delay)
}

// ---------------------------------------------------------------------------
// Main chaos loop
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_lines)]
async fn run_chaos(cfg: ChaosConfig) {
    eprintln!(
        "[chaos] computing oracle (seed={}, clients={}, active={})...",
        cfg.seed, cfg.lifecycle.total_clients, cfg.lifecycle.active_window
    );
    let (pool, total_rows) = oracle::run_oracle(cfg.seed, &cfg.lifecycle);
    let coverage_report = pool.coverage.report();
    let all_covered = pool.coverage.all_covered();
    let mut expected = pool.into_accounts();
    expected.sort_by_key(|a| a.client);
    eprintln!(
        "[chaos] oracle: {} accounts, {total_rows} rows",
        expected.len()
    );

    let csv_path = PathBuf::from("/tmp/chaos_test.csv");
    let db_path = PathBuf::from("/tmp/chaos_test.db");

    eprintln!(
        "[chaos] materializing CSV to {}...",
        csv_path.display()
    );
    materialize_csv(cfg.seed, &cfg.lifecycle, &csv_path);

    let mut rng = SmallRng::seed_from_u64(cfg.seed ^ 0xdead_beef);

    // -----------------------------------------------------------------------
    // Phase A: Independent kill+verify cycles (clean DB each time)
    // -----------------------------------------------------------------------
    eprintln!("[chaos] --- Phase A: independent kill+verify ---");
    let mut counts = KillCounts::new();
    let mut iteration = 0u32;
    let mut consecutive_misses = 0u32;

    while !counts.minimums_met() {
        iteration += 1;
        let (timing, sig, delay) = random_kill_params(&mut rng);

        clean_db(&db_path);
        eprintln!("[chaos] A[{iteration}] {timing:?}/{sig:?} after {delay:?}");

        let killed =
            spawn_and_kill(&cfg.engine, &csv_path, &db_path, delay, sig).await;

        if killed {
            counts.record(timing, sig);
            consecutive_misses = 0;

            dump_db_state(&db_path);

            let stdout = run_to_completion(&cfg.engine, &csv_path, &db_path).await;
            let mut actual = parse_accounts_csv(&stdout);
            actual.sort_by_key(|a| a.client);
            verify_accounts(&expected, &actual);

            eprintln!("[chaos] A[{iteration}] kill + resume verified OK");
        } else {
            consecutive_misses += 1;
            eprintln!("[chaos] A[{iteration}] engine completed before kill");
            if consecutive_misses >= 20 {
                eprintln!(
                    "[chaos] ABORT: engine completes before kills fire. \
                     Use more --clients for longer processing time."
                );
                process::exit(1);
            }
        }
    }

    eprintln!(
        "[chaos] Phase A PASS after {iteration} iterations \
         (early={} mid={} late={} SIGTERM={} SIGKILL={})",
        counts.early, counts.mid, counts.late, counts.sigterm, counts.sigkill
    );

    // -----------------------------------------------------------------------
    // Phase B: Multi-kill accumulative (no DB reset between kills)
    // -----------------------------------------------------------------------
    eprintln!(
        "[chaos] --- Phase B: multi-kill accumulative ({} kills) ---",
        cfg.kills
    );
    clean_db(&db_path);
    let mut multi_kills = 0u32;
    let mut multi_iteration = 0u32;
    let mut multi_misses = 0u32;

    while multi_kills < cfg.kills {
        multi_iteration += 1;
        let (timing, sig, delay) = random_kill_params(&mut rng);

        eprintln!("[chaos] B[{multi_iteration}] {timing:?}/{sig:?} after {delay:?}");

        let killed =
            spawn_and_kill(&cfg.engine, &csv_path, &db_path, delay, sig).await;

        if killed {
            multi_kills += 1;
            multi_misses = 0;
            dump_db_state(&db_path);
            eprintln!(
                "[chaos] B[{multi_iteration}] killed ({multi_kills}/{} done)",
                cfg.kills
            );
        } else {
            multi_misses += 1;
            eprintln!("[chaos] B[{multi_iteration}] engine completed before kill");
            if multi_misses >= 20 {
                eprintln!(
                    "[chaos] ABORT: engine completes before kills fire. \
                     Use more --clients for longer processing time."
                );
                process::exit(1);
            }
            clean_db(&db_path);
        }
    }

    let stdout = run_to_completion(&cfg.engine, &csv_path, &db_path).await;
    let mut actual = parse_accounts_csv(&stdout);
    actual.sort_by_key(|a| a.client);
    verify_accounts(&expected, &actual);
    eprintln!("[chaos] Phase B PASS: {multi_kills} cumulative kills, verified OK");

    // -----------------------------------------------------------------------
    // Phase C: Idempotency test
    // -----------------------------------------------------------------------
    eprintln!("[chaos] --- Phase C: idempotency ---");
    clean_db(&db_path);
    let stdout1 = run_to_completion(&cfg.engine, &csv_path, &db_path).await;

    {
        let conn = rusqlite::Connection::open(&db_path)
            .expect("failed to open DB for state reset");
        conn.execute_batch(
            "DELETE FROM transactions; \
             DELETE FROM accounts; \
             DELETE FROM disputes; \
             UPDATE checkpoint SET last_byte_offset = 0",
        )
        .expect("failed to reset DB state for idempotency test");
    }

    let stdout2 = run_to_completion(&cfg.engine, &csv_path, &db_path).await;

    let mut actual1 = parse_accounts_csv(&stdout1);
    let mut actual2 = parse_accounts_csv(&stdout2);
    actual1.sort_by_key(|a| a.client);
    actual2.sort_by_key(|a| a.client);

    if actual1.len() != actual2.len() {
        eprintln!(
            "[chaos] FAIL: idempotency — account count mismatch ({} vs {})",
            actual1.len(),
            actual2.len()
        );
        process::exit(1);
    }

    let mut mismatches = 0u32;
    for (a, b) in actual1.iter().zip(actual2.iter()) {
        if a != b {
            eprintln!(
                "[chaos] IDEMPOTENCY MISMATCH client {}:\n  \
                 run1: available={} held={} total={} locked={}\n  \
                 run2: available={} held={} total={} locked={}",
                a.client,
                a.available, a.held, a.total, a.locked,
                b.available, b.held, b.total, b.locked,
            );
            mismatches += 1;
        }
    }

    if mismatches > 0 {
        eprintln!("[chaos] FAIL: idempotency — {mismatches} account mismatches");
        process::exit(1);
    }
    eprintln!("[chaos] Phase C PASS: idempotency verified");

    // -----------------------------------------------------------------------
    // Coverage report
    // -----------------------------------------------------------------------
    eprintln!("[chaos] --- Coverage Report ---");
    eprintln!("{coverage_report}");

    if !all_covered {
        eprintln!("[chaos] FAIL: not all edge cases covered");
        process::exit(1);
    }
    eprintln!("[chaos] Coverage: all edge cases fired");

    // -----------------------------------------------------------------------
    // Cleanup
    // -----------------------------------------------------------------------
    clean_db(&db_path);
    let _ = std::fs::remove_file(&csv_path);
    eprintln!("[chaos] temp files cleaned up");

    eprintln!(
        "[chaos] ALL PHASES PASS (seed={}, clients={}, active={}, rows={total_rows}, kills={})",
        cfg.seed,
        cfg.lifecycle.total_clients,
        cfg.lifecycle.active_window,
        cfg.kills
    );
}

// ---------------------------------------------------------------------------
// Subprocess management
// ---------------------------------------------------------------------------

async fn spawn_and_kill(
    engine: &Path,
    csv_path: &Path,
    db_path: &Path,
    delay: Duration,
    signal: KillSignal,
) -> bool {
    let mut child = tokio::process::Command::new(engine)
        .arg(csv_path)
        .env("ENGINE_DB_PATH", db_path.as_os_str())
        .env("RUST_LOG", "warn")
        .stdout(process::Stdio::null())
        .stderr(process::Stdio::null())
        .spawn()
        .expect("failed to spawn engine");

    tokio::select! {
        biased;
        status = child.wait() => {
            let _ = status;
            false
        }
        () = tokio::time::sleep(delay) => {
            kill_child(&mut child, signal).await;
            true
        }
    }
}

async fn kill_child(child: &mut tokio::process::Child, signal: KillSignal) {
    match signal {
        KillSignal::Term => {
            if let Some(pid) = child.id() {
                #[allow(clippy::cast_possible_wrap)]
                let raw_pid = pid as i32;
                nix::sys::signal::kill(
                    nix::unistd::Pid::from_raw(raw_pid),
                    nix::sys::signal::Signal::SIGTERM,
                )
                .ok();
            }
            if tokio::time::timeout(Duration::from_secs(10), child.wait())
                .await
                .is_err()
            {
                child.kill().await.ok();
                child.wait().await.ok();
                eprintln!(
                    "[chaos] WARN: engine did not exit after SIGTERM+10s, force-killed"
                );
            }
        }
        KillSignal::Kill => {
            child.kill().await.ok();
            child.wait().await.ok();
        }
    }
}

async fn run_to_completion(
    engine: &Path,
    csv_path: &Path,
    db_path: &Path,
) -> Vec<u8> {
    let output = tokio::process::Command::new(engine)
        .arg(csv_path)
        .env("ENGINE_DB_PATH", db_path.as_os_str())
        .env("RUST_LOG", "warn")
        .stderr(process::Stdio::null())
        .output()
        .await
        .expect("failed to run engine");

    if !output.status.success() {
        eprintln!(
            "[chaos] FAIL: engine exited with {:?}",
            output.status
        );
        process::exit(1);
    }

    output.stdout
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn materialize_csv(seed: u64, config: &LifecycleConfig, path: &Path) {
    let mut stream = SeededStream::new(seed, config.clone());
    let file = std::fs::File::create(path).expect("failed to create CSV");
    let mut writer = std::io::BufWriter::new(file);
    let mut buf = [0u8; 8192];
    loop {
        let n = stream.read(&mut buf).expect("stream read failed");
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n]).expect("file write failed");
    }
    writer.flush().expect("flush failed");
    eprintln!(
        "[chaos] materialized {} rows",
        stream.row_index()
    );
}

fn dump_db_state(db_path: &Path) {
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        eprintln!("[chaos] (no DB to inspect)");
        return;
    };
    let checkpoint: i64 = conn
        .query_row(
            "SELECT last_byte_offset FROM checkpoint WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let n_accounts: i64 = conn
        .query_row("SELECT COUNT(*) FROM accounts", [], |r| r.get(0))
        .unwrap_or(0);
    let n_disputes: i64 = conn
        .query_row("SELECT COUNT(*) FROM disputes", [], |r| r.get(0))
        .unwrap_or(0);
    let n_txs: i64 = conn
        .query_row("SELECT COUNT(*) FROM transactions", [], |r| r.get(0))
        .unwrap_or(0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let row_est = if checkpoint as u64 > HEADER_LEN {
        (checkpoint as u64 - HEADER_LEN) / ROW_SIZE
    } else {
        0
    };
    eprintln!(
        "[chaos] DB: checkpoint={checkpoint} (~row {row_est}), \
         accounts={n_accounts}, disputes={n_disputes}, txs={n_txs}"
    );
}

fn clean_db(db_path: &Path) {
    let _ = std::fs::remove_file(db_path);
    let _ = std::fs::remove_file(format!("{}-wal", db_path.display()));
    let _ = std::fs::remove_file(format!("{}-shm", db_path.display()));
}

fn parse_accounts_csv(data: &[u8]) -> Vec<Account> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(true)
        .trim(csv::Trim::All)
        .from_reader(data);

    reader
        .deserialize()
        .map(|r| r.expect("failed to parse account"))
        .collect()
}

fn verify_accounts(expected: &[Account], actual: &[Account]) {
    if expected.len() != actual.len() {
        eprintln!(
            "[chaos] FAIL: account count mismatch: expected={}, actual={}",
            expected.len(),
            actual.len()
        );
        process::exit(1);
    }

    let mut mismatches = 0;
    for (exp, act) in expected.iter().zip(actual.iter()) {
        if exp.client != act.client
            || exp.available != act.available
            || exp.held != act.held
            || exp.total != act.total
            || exp.locked != act.locked
        {
            eprintln!("[chaos] MISMATCH client {}:", exp.client);
            eprintln!(
                "  expected: available={} held={} total={} locked={}",
                exp.available, exp.held, exp.total, exp.locked
            );
            eprintln!(
                "  actual:   available={} held={} total={} locked={}",
                act.available, act.held, act.total, act.locked
            );
            mismatches += 1;
        }
    }

    if mismatches > 0 {
        eprintln!("[chaos] FAIL: {mismatches} account mismatches");
        process::exit(1);
    }
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

fn parse_args() -> ChaosConfig {
    let args: Vec<String> = env::args().collect();
    let mut seed: Option<u64> = None;
    let mut clients: Option<u32> = None;
    let mut active: Option<usize> = None;
    let mut kills: Option<u32> = None;
    let mut engine: Option<PathBuf> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(parse_val(&args, i, "--seed"));
            }
            "--clients" => {
                i += 1;
                clients = Some(parse_val(&args, i, "--clients"));
            }
            "--active" => {
                i += 1;
                active = Some(parse_val(&args, i, "--active"));
            }
            "--kills" => {
                i += 1;
                kills = Some(parse_val(&args, i, "--kills"));
            }
            "--engine" => {
                i += 1;
                engine = args.get(i).map(PathBuf::from);
                if engine.is_none() {
                    eprintln!("--engine requires a path");
                    process::exit(1);
                }
            }
            other => {
                eprintln!("unknown argument: {other}");
                print_usage();
                process::exit(1);
            }
        }
        i += 1;
    }

    let seed = seed.unwrap_or_else(|| {
        print_usage();
        process::exit(1);
    });

    let mut lifecycle = LifecycleConfig::default();
    if let Some(c) = clients {
        lifecycle.total_clients = c;
    }
    if let Some(a) = active {
        lifecycle.active_window = a;
    }

    let kills = kills.unwrap_or(10);
    let engine =
        engine.unwrap_or_else(|| PathBuf::from("target/release/transactions_processor"));

    ChaosConfig {
        seed,
        lifecycle,
        kills,
        engine,
    }
}

fn parse_val<T: std::str::FromStr>(args: &[String], idx: usize, flag: &str) -> T {
    args.get(idx)
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| {
            eprintln!("{flag} requires a value");
            process::exit(1);
        })
}

fn print_usage() {
    eprintln!(
        "Usage: chaos --seed <u64> [--clients <u32>] [--active <usize>] \
         [--kills <u32>] [--engine <path>]\n\n\
         Spawns the engine, randomly kills it, verifies correctness against oracle.\n\
         --clients: total unique clients (default: 5000)\n\
         --active:  max concurrent active clients (default: 1000)\n\
         --kills:   number of accumulative kills in Phase B (default: 10)\n\
         Default --engine: target/release/transactions_processor"
    );
}
