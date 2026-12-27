//! One smooth clock for everything that comes from a sender.
//!
//! The demuxer dates packets by when they arrive. An uneven sender (FFmpeg reading a file strays
//! by up to 0.5 s) therefore shakes every timestamp, and picture and sound follow at different
//! speeds: 93 ms apart in the worst case measured. Here arrival times are smoothed first, so that
//! whatever correction remains moves both together.

use std::collections::VecDeque;

const PCR_HZ: i128 = 27_000_000;
const PCR_CYCLE: u64 = (1 << 33) * 300;
/// Delays only ever add up on the way, so the smallest of the last second is the true one.
const WINDOW_NS: i64 = 1_000_000_000;
/// A shorter window right after a stall holds only packets that were stuck in it.
const TRUSTED_WINDOW_NS: i64 = 800_000_000;
/// A session this young is not on air yet, so a jump costs nothing.
const YOUNG_NS: i64 = 1_500_000_000;
/// Five times faster than any real clock drifts; the audio servo follows within 1 ms.
const FINE_SPEED: f64 = 0.0005;
const COARSE_SPEED: f64 = 0.0025;
const COARSE_ERROR_NS: f64 = 40e6;
/// The sender restarted its timestamps, or the demuxer will assume so.
const DISCONTINUITY_NS: i64 = 1_000_000_000;

struct Stream {
    pcr: u64,
    /// Sender's time, counted from the arrival of the first reference.
    sent_ns: i64,
    started_ns: i64,
    arrived_ns: i64,
    /// Arrival minus sending time, smoothed.
    delay_ns: f64,
    /// (arrival, delay) of the last second.
    window: VecDeque<(i64, i64)>,
}

/// Turns the arrival of each clock reference (PCR) into the arrival over an even network.
pub struct InputClock {
    /// More than this cannot wait for a slew: frames would miss their slot.
    late_limit_ns: f64,
    stream: Option<Stream>,
    jumps: u64,
    last_packet: Option<i64>,
}

impl InputClock {
    pub fn new(late_limit_ns: i64) -> Self {
        Self {
            late_limit_ns: late_limit_ns as f64,
            stream: None,
            jumps: 0,
            last_packet: None,
        }
    }

    /// Corrections too large to spread over time. Each one is a visible and audible skip.
    pub fn jumps(&self) -> u64 {
        self.jumps
    }

    /// How uneven the arrivals of the last second were.
    pub fn jitter_ns(&self) -> i64 {
        let delays = self.stream.iter().flat_map(|s| &s.window).map(|&(_, d)| d);
        let (low, high) = delays.fold((i64::MAX, i64::MIN), |(low, high), d| {
            (low.min(d), high.max(d))
        });
        high.saturating_sub(low).max(0)
    }

    pub fn reset(&mut self) {
        self.stream = None;
        self.last_packet = None;
        self.jumps += 1;
    }

    pub fn packet_time(&mut self, arrival: i64) -> Option<u64> {
        let elapsed = arrival
            .saturating_sub(self.stream.as_ref()?.arrived_ns)
            .max(0);
        let candidate = self.current_ns()?.saturating_add(elapsed).max(0);
        let at = candidate.max(self.last_packet.unwrap_or(0));
        self.last_packet = Some(at);
        Some(at as u64)
    }

    pub fn current_ns(&self) -> Option<i64> {
        let stream = self.stream.as_ref()?;
        Some(stream.sent_ns + stream.delay_ns.round() as i64)
    }

    pub fn observe(&mut self, pcr: u64, arrived_ns: i64) -> i64 {
        let late_limit_ns = self.late_limit_ns;
        let followed = self
            .stream
            .as_mut()
            .and_then(|stream| stream.advance(pcr, arrived_ns, late_limit_ns));
        match followed {
            Some(has_jumped) => self.jumps += u64::from(has_jumped),
            None => self.stream = Some(Stream::start(pcr, arrived_ns)),
        }
        self.current_ns().unwrap_or(arrived_ns)
    }
}

impl Stream {
    fn start(pcr: u64, arrived_ns: i64) -> Self {
        Self {
            pcr,
            sent_ns: arrived_ns,
            started_ns: arrived_ns,
            arrived_ns,
            delay_ns: 0.0,
            window: VecDeque::from([(arrived_ns, 0)]),
        }
    }

    /// Whether the correction jumped, or `None` if this reference does not continue the stream.
    fn advance(&mut self, pcr: u64, arrived_ns: i64, late_limit_ns: f64) -> Option<bool> {
        let ticks = (pcr + PCR_CYCLE - self.pcr) % PCR_CYCLE;
        let sent_ns = self.sent_ns + (i128::from(ticks) * 1_000_000_000 / PCR_HZ) as i64;
        let delay_ns = arrived_ns - sent_ns;
        // A reference from the past looks like almost one whole cycle ahead.
        if (delay_ns - self.delay_ns.round() as i64).abs() > DISCONTINUITY_NS {
            return None;
        }
        let elapsed_ns = (arrived_ns - self.arrived_ns).clamp(0, WINDOW_NS);
        (self.pcr, self.sent_ns, self.arrived_ns) = (pcr, sent_ns, arrived_ns);
        self.window.push_back((arrived_ns, delay_ns));
        while self
            .window
            .front()
            .is_some_and(|&(at, _)| arrived_ns - at > WINDOW_NS)
        {
            self.window.pop_front();
        }
        Some(self.correct(elapsed_ns, late_limit_ns))
    }

    fn correct(&mut self, elapsed_ns: i64, late_limit_ns: f64) -> bool {
        let is_young = self.arrived_ns - self.started_ns < YOUNG_NS;
        let oldest_ns = self.window.front().map_or(self.arrived_ns, |&(at, _)| at);
        if !is_young && self.arrived_ns - oldest_ns < TRUSTED_WINDOW_NS {
            return false;
        }
        let smallest = self.window.iter().map(|&(_, delay)| delay).min();
        let error_ns = smallest.unwrap_or(0) as f64 - self.delay_ns;
        let is_too_late = error_ns > late_limit_ns;
        if is_young || is_too_late {
            self.delay_ns += error_ns;
            return !is_young;
        }
        let speed = if error_ns.abs() > COARSE_ERROR_NS {
            COARSE_SPEED
        } else {
            FINE_SPEED
        };
        let limit_ns = speed * elapsed_ns as f64;
        self.delay_ns += error_ns.clamp(-limit_ns, limit_ns);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP_NS: i64 = 25_000_000;
    const LATE_LIMIT_NS: i64 = 80_000_000;

    fn ticks(ns: i64) -> u64 {
        (i128::from(ns) * PCR_HZ / 1_000_000_000) as u64 % PCR_CYCLE
    }

    /// Sends one reference every 25 ms, delayed by `delay_ns(sent)`, and returns
    /// (sent, corrected delay) and the clock.
    fn run(
        seconds: i64,
        first_ns: i64,
        delay_ns: impl Fn(i64) -> i64,
    ) -> (Vec<(i64, i64)>, InputClock) {
        let mut clock = InputClock::new(LATE_LIMIT_NS);
        let sent = (0..seconds * 1_000_000_000 / STEP_NS).map(|n| n * STEP_NS);
        let corrected = sent
            .map(|at| {
                (
                    at,
                    clock.observe(ticks(first_ns + at), at + delay_ns(at)) - at,
                )
            })
            .collect();
        (corrected, clock)
    }

    /// Largest change of the correction from one reference to the next, once on air.
    fn worst_step(corrected: &[(i64, i64)]) -> i64 {
        let on_air = &corrected[80..];
        let steps = on_air.windows(2).map(|pair| (pair[1].1 - pair[0].1).abs());
        steps.max().unwrap_or(0)
    }

    #[test]
    fn removes_the_jitter_of_the_network_and_reports_it() {
        let noise = |at: i64| (at / STEP_NS * 7919 % 31) * 1_000_000;
        let (corrected, clock) = run(60, 0, noise);
        assert!(corrected[80..]
            .iter()
            .all(|(_, delay)| delay.abs() < 1_000_000));
        assert_eq!(clock.jitter_ns(), 30_000_000);
        assert_eq!(clock.jumps(), 0);
    }

    #[test]
    fn follows_the_clock_of_the_sender() {
        for ppm in [-100, -30, 30, 100] {
            let drift = |at: i64| at / 1_000_000 * ppm;
            let (corrected, clock) = run(3_600, 0, drift);
            let (at, delay) = corrected[corrected.len() - 1];
            assert!((delay - drift(at)).abs() < 1_000_000, "{ppm} ppm: {delay}");
            assert_eq!(clock.jumps(), 0, "{ppm} ppm");
        }
    }

    #[test]
    fn spreads_a_burst_over_time() {
        // FFmpeg gaining 0.5 s in 10 s.
        let gain = |at: i64| -(at / 20).min(500_000_000);
        let (corrected, clock) = run(300, 0, gain);
        assert!(worst_step(&corrected) <= STEP_NS / 400 + 1);
        assert_eq!(corrected[corrected.len() - 1].1, -500_000_000);
        assert_eq!(clock.jumps(), 0);
    }

    #[test]
    fn advances_between_references_and_resets_on_discontinuity() {
        let mut clock = InputClock::new(50000000);
        clock.observe(0, 1000);
        assert_eq!(clock.packet_time(2000), Some(2000));
        assert_eq!(clock.packet_time(1500), Some(2000));
        clock.reset();
        assert_eq!(clock.packet_time(5000), None);
    }
    #[test]
    fn jumps_once_when_the_stream_is_too_late_to_wait() {
        let route_change = |at: i64| if at < 10_000_000_000 { 0 } else { 120_000_000 };
        let (corrected, clock) = run(20, 0, route_change);
        assert_eq!(corrected[corrected.len() - 1].1, 120_000_000);
        assert_eq!(clock.jumps(), 1);
    }

    #[test]
    fn ignores_the_packets_released_after_a_stall() {
        // Nothing arrives between 10 s and 10.9 s, then everything at once.
        let stall = |at: i64| (10_900_000_000 - at).max(0) * i64::from(at >= 10_000_000_000);
        let (corrected, clock) = run(20, 0, stall);
        assert_eq!(worst_step(&corrected), 0);
        assert_eq!(clock.jumps(), 0);
    }

    #[test]
    fn crosses_the_wrap_of_the_reference() {
        let cycle_ns = (i128::from(PCR_CYCLE) * 1_000_000_000 / PCR_HZ) as i64;
        let (corrected, clock) = run(20, cycle_ns - 10_000_000_000, |_| 0);
        assert!(corrected.iter().all(|(_, delay)| delay.abs() < 1_000));
        assert_eq!(clock.jumps(), 0);
    }

    #[test]
    fn starts_over_when_the_sender_restarts_its_clock() {
        for restarted_ns in [0, 3_600_000_000_000] {
            let (_, mut clock) = run(20, 600_000_000_000, |_| 0);
            let arrived = 20_000_000_000;
            assert_eq!(clock.observe(ticks(restarted_ns), arrived), arrived);
            let next = arrived + STEP_NS;
            assert_eq!(clock.observe(ticks(restarted_ns + STEP_NS), next), next);
        }
    }
}
