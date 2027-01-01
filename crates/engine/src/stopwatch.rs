//! CPU time of one call on this thread, for the ignored `cost_` tests:
//! `cargo test --release -p bme-engine --lib -- --ignored --nocapture --test-threads 1 cost_`

/// Prints the median, lowest and highest of nine rounds, in microseconds of CPU per call.
pub fn cost(label: &str, calls: u32, mut work: impl FnMut()) -> f64 {
    let mut rounds: Vec<f64> = (0..9)
        .map(|_| {
            let started = thread_cpu_ns();
            (0..calls).for_each(|_| work());
            (thread_cpu_ns() - started) as f64 / f64::from(calls) / 1e3
        })
        .collect();
    rounds.sort_by(f64::total_cmp);
    println!(
        "{label:<58} {:>10.3} us  [{:.3} to {:.3}]",
        rounds[4], rounds[0], rounds[8]
    );
    rounds[4]
}

fn thread_cpu_ns() -> i64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: writes one timespec that outlives the call.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
    time.tv_sec * 1_000_000_000 + time.tv_nsec
}

/// Repeatable noise between 0 and `u32::MAX`.
pub fn noise(seed: u32) -> impl FnMut() -> u32 {
    let mut state = seed | 1;
    move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    }
}
