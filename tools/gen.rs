use std::env;
use std::io::{self, Read, Write};
use std::process;

use transactions_processor::chaos::{oracle, stream::SeededStream};

fn main() {
    let args = parse_args();

    if args.oracle {
        run_oracle(args.seed, args.rows);
    } else {
        run_generate(args.seed, args.rows, args.coverage);
    }
}

struct Args {
    seed: u64,
    rows: u64,
    oracle: bool,
    coverage: bool,
}

fn parse_args() -> Args {
    let args: Vec<String> = env::args().collect();
    let mut seed: Option<u64> = None;
    let mut rows: Option<u64> = None;
    let mut oracle = false;
    let mut coverage = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(
                    args.get(i)
                        .and_then(|s| s.parse().ok())
                        .unwrap_or_else(|| {
                            eprintln!("--seed requires a u64 value");
                            process::exit(1);
                        }),
                );
            }
            "--rows" => {
                i += 1;
                rows = Some(
                    args.get(i)
                        .and_then(|s| s.parse().ok())
                        .unwrap_or_else(|| {
                            eprintln!("--rows requires a u64 value");
                            process::exit(1);
                        }),
                );
            }
            "--oracle" => oracle = true,
            "--coverage" => coverage = true,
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
    let rows = rows.unwrap_or_else(|| {
        print_usage();
        process::exit(1);
    });

    Args {
        seed,
        rows,
        oracle,
        coverage,
    }
}

fn print_usage() {
    eprintln!(
        "Usage: gen --seed <u64> --rows <u64> [--oracle] [--coverage]\n\n\
         Modes:\n  \
         (default)   Write generated CSV to stdout\n  \
         --oracle    Write expected accounts CSV to stdout\n  \
         --coverage  Print coverage report to stderr after generation"
    );
}

fn run_oracle(seed: u64, rows: u64) {
    let mut accounts = oracle::compute_expected(seed, rows);
    accounts.sort_by_key(|a| a.client);

    let stdout = io::stdout();
    let mut wtr = csv::Writer::from_writer(stdout.lock());
    for account in &accounts {
        wtr.serialize(account).expect("failed to write account");
    }
    wtr.flush().expect("failed to flush");
}

fn run_generate(seed: u64, rows: u64, show_coverage: bool) {
    let mut stream = SeededStream::new(seed, rows);
    let stdout = io::stdout();
    let mut out = stdout.lock();

    let mut buf = [0u8; 8192];
    loop {
        let n = stream.read(&mut buf).expect("stream read failed");
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).expect("stdout write failed");
    }

    if show_coverage {
        let pool = stream.into_pool();
        eprintln!("Coverage Report (seed={seed}, rows={rows}):");
        eprintln!("{}", pool.coverage.report());
        if !pool.coverage.all_covered() {
            eprintln!("WARNING: not all edge cases covered");
        }
    }
}

