//! `cargo run --release -- [seconds] [seed]` fuzzes every target, sharing the time between them.
//! `cargo run --release -- replay <target> <hex>` runs one input again.

mod input;
mod subject;
mod targets;

use input::{Rng, mutate};
// The copied driver code says `crate::net`.
use std::panic::{AssertUnwindSafe, catch_unwind};
use subject::net;

use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use targets::{ALL, Target};

/// An input still running after this long counts as a hang.
const HANG: Duration = Duration::from_secs(20);
const USAGE: &str = "usage: [seconds] [seed] | replay <target> <hex>";

/// The input being run, for the watchdog to print.
#[derive(Default)]
struct Current {
    target: &'static str,
    input: Vec<u8>,
    serial: u64,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

fn report(what: &str, target: &str, input: &[u8]) {
    let h = hex(input);
    eprintln!(
        "\n{what} in target `{target}`, input of {} bytes:",
        input.len()
    );
    eprintln!("{h}");
    eprintln!("replay: cargo run --release -- replay {target} <the hex above>");
}

fn watchdog(current: Arc<Mutex<Current>>) {
    std::thread::spawn(move || {
        let mut last = 0;
        loop {
            std::thread::sleep(HANG);
            let c = current.lock().unwrap_or_else(|e| e.into_inner());
            if c.serial == last {
                report("HANG", c.target, &c.input);
                std::process::exit(1);
            }
            last = c.serial;
        }
    });
}

/// Runs `target` until `limit`; returns how many inputs it took, or the one that panicked.
fn fuzz(
    target: &Target,
    limit: Duration,
    rng: &mut Rng,
    current: &Mutex<Current>,
) -> Result<u64, Vec<u8>> {
    let seeds = (target.seeds)();
    let started = Instant::now();
    let mut count = 0u64;
    // Seeds first: each must pass untouched.
    let mut pending = seeds.iter();
    loop {
        let input = match pending.next() {
            Some(seed) => seed.clone(),
            None if started.elapsed() >= limit => return Ok(count),
            None => mutate(rng, &seeds),
        };
        {
            let mut c = current.lock().unwrap_or_else(|e| e.into_inner());
            c.target = target.name;
            c.input.clone_from(&input);
            c.serial += 1;
        }
        // An exact-size copy, so any read past the end is out of bounds.
        let exact: Box<[u8]> = input.into_boxed_slice();
        if catch_unwind(AssertUnwindSafe(|| (target.run)(&exact))).is_err() {
            return Err(exact.into_vec());
        }
        count += 1;
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let ["replay", name, data] = args[..] {
        let (Some(t), Some(data)) = (ALL.iter().find(|t| t.name == name), unhex(data)) else {
            eprintln!("unknown target or bad hex");
            return ExitCode::from(2);
        };
        (t.run)(&data);
        println!("{name}: ok");
        return ExitCode::SUCCESS;
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let (secs, seed) = match args[..] {
        [] => (Some(60), None),
        [s] => (s.parse::<u64>().ok(), None),
        [s, seed] => (s.parse().ok(), Some(seed.parse::<u64>().ok())),
        _ => (None, None),
    };
    let seed = seed.unwrap_or_else(|| now.ok().map(|d| d.as_nanos() as u64));
    let (Some(secs), Some(seed)) = (secs, seed) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let share = Duration::from_millis(secs.saturating_mul(1000) / ALL.len() as u64);
    let current = Arc::new(Mutex::new(Current::default()));
    watchdog(current.clone());
    let mut rng = Rng::new(seed);
    println!("seed {seed}, {secs} s over {} targets", ALL.len());
    let mut total = 0;
    for t in ALL {
        match fuzz(t, share, &mut rng, &current) {
            Ok(n) => {
                println!("{:14} {n:>12} inputs  ok", t.name);
                total += n;
            }
            Err(input) => {
                report("FAILURE", t.name, &input);
                return ExitCode::FAILURE;
            }
        }
    }
    println!("{:14} {total:>12} inputs  ok", "total");
    ExitCode::SUCCESS
}
