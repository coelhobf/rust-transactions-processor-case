use std::env;
use std::io::{self, Read, Write};
use std::process;

use transactions_processor::chaos::{
    oracle,
    state::LifecycleConfig,
    stream::SeededStream,
};

fn main() {
    let args = parse_args();

    if args.oracle {
        run_oracle(args.seed, &args.config);
    } else {
        run_generate(args.seed, args.config, args.coverage);
    }
}

struct Args {
    seed: u64,
    config: LifecycleConfig,
    oracle: bool,
    coverage: bool,
}

fn parse_args() -> Args {
    let args: Vec<String> = env::args().collect();
    let mut seed: Option<u64> = None;
    let mut clients: Option<u32> = None;
    let mut active: Option<usize> = None;
    let mut oracle = false;
    let mut coverage = false;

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

    let mut config = LifecycleConfig::default();
    if let Some(c) = clients {
        config.total_clients = c;
    }
    if let Some(a) = active {
        config.active_window = a;
    }

    Args {
        seed,
        config,
        oracle,
        coverage,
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
        "Usage: gen --seed <u64> [--clients <u32>] [--active <usize>] [--oracle] [--coverage]\n\n\
         Options:\n  \
         --seed     RNG seed (required)\n  \
         --clients  Total unique clients (default 5000)\n  \
         --active   Max concurrent active clients (default 1000)\n  \
         --oracle   Write expected accounts CSV to stdout\n  \
         --coverage Print coverage report to stderr after generation"
    );
}

fn run_oracle(seed: u64, config: &LifecycleConfig) {
    let (mut accounts, total_rows) = oracle::compute_expected(seed, config);
    accounts.sort_by_key(|a| a.client);

    eprintln!("oracle: {total_rows} rows, {} accounts", accounts.len());

    let stdout = io::stdout();
    let mut wtr = csv::Writer::from_writer(stdout.lock());
    for account in &accounts {
        wtr.serialize(account).expect("failed to write account");
    }
    wtr.flush().expect("failed to flush");
}

fn run_generate(seed: u64, config: LifecycleConfig, show_coverage: bool) {
    let mut stream = SeededStream::new(seed, config);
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

    let total_rows = stream.row_index();
    eprintln!("generated {total_rows} rows");

    if show_coverage {
        let pool = stream.into_pool();
        eprintln!("Coverage Report (seed={seed}):");
        eprintln!("{}", pool.coverage.report());
        if !pool.coverage.all_covered() {
            eprintln!("WARNING: not all edge cases covered");
        }
    }
}
