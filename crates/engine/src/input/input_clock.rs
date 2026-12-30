//! One smooth clock for everything that comes from a sender.
//! A program clock reference (PCR) is a sample of that clock in the transport stream.
//!
//! The demuxer dates packets by when they arrive. An uneven sender (FFmpeg reading a file strays
//! by up to 0.5 s) therefore shakes every timestamp, and picture and sound follow at different
//! speeds: 93 ms apart in the worst case measured. Here arrival times are smoothed first, so that
//! whatever correction remains moves both together.

use std::collections::VecDeque;

/// MPEG-TS PCR ticks at 27 MHz (33-bit 90 kHz base times 300 plus a 9-bit extension).
const PCR_HZ: i128 = 27_000_000;
/// 33-bit × 300 wrap period (~26.5 hours).
const PCR_CYCLE: u64 = (1 << 33) * 300;
/// Delays only ever add up on the way, so the smallest of the last second is the true one.
const WINDOW_NS: i64 = 1_000_000_000;
/// A shorter window right after a stall holds only packets that were stuck in it.
const TRUSTED_WINDOW_NS: i64 = 800_000_000;
/// Allow abrupt corrections while the estimate is settling.
const YOUNG_NS: i64 = 1_500_000_000;
/// Five times faster than any real clock drifts; the audio servo follows within 1 ms.
/// Dimensionless `s/s` ratio (500 ppm / 0.05%).
const FINE_SPEED: f64 = 0.0005;
/// Dimensionless `s/s` ratio (2,500 ppm / 0.25%).
const COARSE_SPEED: f64 = 0.0025;
const COARSE_ERROR_NS: f64 = 40e6;
/// The sender restarted its timestamps, or the demuxer will assume so.
const DISCONTINUITY_NS: i64 = 1_000_000_000;
/// A longer step between two references is another clock.
const MAX_STEP_NS: i64 = 10_000_000_000;

struct Stream {
    pcr: u64,
    /// Sender's time, counted from the arrival of the first reference.
    sent_ns: i64,
    started_ns: i64,
    arrived_ns: i64,
    /// Arrival minus sending time, smoothed (e.g., sender=10 s, arrived=10.2 s -> delay=+0.2 s).
    delay_ns: f64,
    /// (arrival, delay) of the last second.
    window: VecDeque<(i64, i64)>,
}

/// Turns the arrival of each clock reference (PCR) into the arrival over an even network.
pub struct InputClock {
    /// More than this cannot wait for a slew: frames would miss their slot.
    late_limit_ns: f64,
    stream: Option<Stream>,
    /// Of the last reference: units sent before a discontinuity are still on their way out.
    delay_ns: i64,
    jumps: u64,
}

impl InputClock {
    /// Set the late arrival limit in nanoseconds after allowing time for decoding.
    pub fn new(late_limit_ns: i64) -> Self {
        Self {
            late_limit_ns: late_limit_ns as f64,
            stream: None,
            delay_ns: 0,
            jumps: 0,
        }
    }

    /// Count resets, restarts of an existing clock and abrupt timing corrections.
    pub fn jumps(&self) -> u64 {
        self.jumps
    }

    /// Peak-to-peak delay in nanoseconds over the current window, zero when empty.
    pub fn jitter_ns(&self) -> i64 {
        let delays = self.stream.iter().flat_map(|s| &s.window).map(|&(_, d)| d);
        let (low, high) = delays.fold((i64::MAX, i64::MIN), |(low, high), d| {
            (low.min(d), high.max(d))
        });
        high.saturating_sub(low).max(0)
    }

    /// While young, the correction jumps freely.
    pub fn is_young(&self) -> bool {
        self.stream.as_ref().is_none_or(Stream::is_young)
    }

    /// Forget the reference sequence but retain the offset for units still in flight.
    pub fn reset(&mut self) {
        self.stream = None;
        self.jumps += 1;
    }

    /// Sender time in nanoseconds, or None without a nonnegative estimate.
    /// Packets between two references take the time of the last one: their own arrival is uneven,
    /// and would bring back the jitter that was taken out.
    ///
    /// This is the clock of the sender alone: the demuxer smooths what it gets a second time, and
    /// would take 125 references to follow a correction.
    pub fn packet_time(&self) -> Option<u64> {
        u64::try_from(self.stream.as_ref()?.sent_ns).ok()
    }

    /// What the demuxed units still have to be moved by.
    pub fn delay_ns(&self) -> i64 {
        self.delay_ns
    }

    /// Corrected arrival time of the latest reference, or None before a reference or after reset.
    pub fn current_ns(&self) -> Option<i64> {
        let stream = self.stream.as_ref()?;
        Some(stream.sent_ns + stream.delay_ns.round() as i64)
    }

    /// Pair a 27 MHz sender clock reading with its arrival in program nanoseconds.
    /// Return the corrected arrival time in nanoseconds.
    pub fn observe(&mut self, pcr: u64, arrived_ns: i64) -> i64 {
        let late_limit_ns = self.late_limit_ns;
        let followed = self
            .stream
            .as_mut()
            .and_then(|stream| stream.advance(pcr, arrived_ns, late_limit_ns));
        match followed {
            Some(has_jumped) => self.jumps += u64::from(has_jumped),
            None => {
                self.jumps += u64::from(self.stream.is_some());
                self.stream = Some(self.restart(pcr, arrived_ns));
            }
        }
        if let Some(stream) = &self.stream {
            self.delay_ns = stream.delay_ns.round() as i64;
        }
        self.current_ns().unwrap_or(arrived_ns)
    }

    /// After a stall the references go on where they stopped, and so does the time of the sender:
    /// the demuxer would otherwise see a step that it follows slowly. A short step back is followed
    /// too, because the demuxer takes only a longer one for a new clock.
    fn restart(&self, pcr: u64, arrived_ns: i64) -> Stream {
        let continued = self
            .stream
            .as_ref()
            .map(|old| (old.sent_ns, old.signed_step_ns(pcr)))
            .filter(|&(_, step_ns)| (-DISCONTINUITY_NS..MAX_STEP_NS).contains(&step_ns))
            .map(|(sent_ns, step_ns)| sent_ns + step_ns);
        Stream::start(
            pcr,
            arrived_ns,
            continued.unwrap_or(arrived_ns - self.delay_ns),
        )
    }
}

impl Stream {
    fn step_ns(&self, pcr: u64) -> i64 {
        let ticks = (pcr + PCR_CYCLE - self.pcr) % PCR_CYCLE;
        (i128::from(ticks) * 1_000_000_000 / PCR_HZ) as i64
    }

    fn signed_step_ns(&self, pcr: u64) -> i64 {
        let cycle_ns = (i128::from(PCR_CYCLE) * 1_000_000_000 / PCR_HZ) as i64;
        let step_ns = self.step_ns(pcr);
        if step_ns > cycle_ns / 2 {
            step_ns - cycle_ns
        } else {
            step_ns
        }
    }

    fn start(pcr: u64, arrived_ns: i64, sent_ns: i64) -> Self {
        let delay_ns = arrived_ns - sent_ns;
        Self {
            pcr,
            sent_ns,
            started_ns: arrived_ns,
            arrived_ns,
            delay_ns: delay_ns as f64,
            window: VecDeque::from([(arrived_ns, delay_ns)]),
        }
    }

    fn is_young(&self) -> bool {
        self.arrived_ns - self.started_ns < YOUNG_NS
    }

    /// Whether the correction jumped, or `None` if this reference does not continue the stream.
    fn advance(&mut self, pcr: u64, arrived_ns: i64, late_limit_ns: f64) -> Option<bool> {
        let sent_ns = self.sent_ns + self.step_ns(pcr);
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
        let is_young = self.is_young();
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
    fn has_no_time_after_a_discontinuity() {
        let mut clock = InputClock::new(LATE_LIMIT_NS);
        clock.observe(0, 1000);
        assert_eq!(clock.packet_time(), Some(1000));
        clock.reset();
        assert_eq!(clock.packet_time(), None);
        clock.observe(0, 2000);
        assert_eq!(clock.jumps(), 1);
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

    /// The demuxer has a slow filter of its own: any slide here is lip-sync error for up to 50 s.
    #[test]
    fn hands_the_demuxer_the_even_clock_of_the_sender_through_every_hang() {
        for (hang_ms, speed_percent) in [
            (500, 120),
            (900, 130),
            (1_500, 150),
            (1_500, 200),
            (1_800, 300),
        ] {
            let mut clock = InputClock::new(LATE_LIMIT_NS);
            let late_ns = |at: i64| {
                let caught_up = (at - 10_000_000_000) * (speed_percent - 100) / speed_percent;
                (hang_ms * 1_000_000 - caught_up).max(0) * i64::from(at >= 10_000_000_000)
            };
            for at in (0..40_000_000_000).step_by(STEP_NS as usize) {
                clock.observe(ticks(at), at + late_ns(at));
                let handed_ns = clock.packet_time().unwrap() as i64;
                assert!(
                    (handed_ns - at).abs() < 100_000,
                    "{hang_ms} ms, {speed_percent}%: {}",
                    handed_ns - at
                );
            }
        }
    }

    #[test]
    fn follows_a_short_step_back_of_the_sender() {
        for step_ns in [100_000_000, 500_000_000, 900_000_000] {
            let mut clock = InputClock::new(LATE_LIMIT_NS);
            for at in (0..20_000_000_000).step_by(STEP_NS as usize) {
                let stepped_ns = step_ns * i64::from(at >= 10_000_000_000);
                let corrected_ns = clock.observe(ticks(at + 1_000_000_000 - stepped_ns), at);
                assert!((corrected_ns - at).abs() < 100_000);
                assert!((clock.delay_ns() - stepped_ns).abs() < 100_000);
            }
        }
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
            assert_eq!(clock.jumps(), 1);
            let next = arrived + STEP_NS;
            assert_eq!(clock.observe(ticks(restarted_ns + STEP_NS), next), next);
        }
    }
}
