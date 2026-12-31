//! Finds timestamps that make no sense before they reach a decoder.
//!
//! A live mixer runs ahead for as long as every input has data. One picture dated 10 s ahead makes
//! it produce those 10 s at once and then nothing until the clock gets there, and the decoder
//! gives the same wrong time to all the pictures that follow.

const NS_PER_SECOND: i64 = 1_000_000_000;
/// Hard limit on how far presentation may lead the program clock, in nanoseconds.
pub const MAX_LEAD_NS: i64 = 3 * NS_PER_SECOND;
/// Senders that read a file stray by up to 0.5 s.
const MAX_JUMP_NS: i64 = NS_PER_SECOND;
/// Reject 50 consecutive strays (~1 s); the 51st establishes a new baseline.
const STRAYS_BEFORE_FOLLOWING: u32 = 50;

/// One per elementary stream and session.
#[derive(Default)]
pub struct StampGuard {
    /// How far ahead of the clock the units of this stream come, at most.
    usual_lead_ns: Option<i64>,
    strays: u32,
}

impl StampGuard {
    /// Compare the lead over program time, in nanoseconds, with the highest accepted lead.
    /// After 50 consecutive strays, the 51st establishes a new baseline within `MAX_LEAD_NS`.
    pub fn is_plausible(&mut self, lead_ns: i64) -> bool {
        let limit_ns = self
            .usual_lead_ns
            .map_or(MAX_LEAD_NS, |usual| usual.max(0) + MAX_JUMP_NS)
            .min(MAX_LEAD_NS);
        if lead_ns <= limit_ns {
            self.strays = 0;
            self.usual_lead_ns = Some(self.usual_lead_ns.map_or(lead_ns, |u| u.max(lead_ns)));
            return true;
        }
        self.strays += 1;
        if self.strays <= STRAYS_BEFORE_FOLLOWING || lead_ns > MAX_LEAD_NS {
            return false;
        }
        self.strays = 0;
        self.usual_lead_ns = Some(lead_ns);
        true
    }

    /// The first of a row: the one worth a line in the log.
    pub fn has_just_strayed(&self) -> bool {
        self.strays == 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 1_000_000;

    fn guard_after(leads_ms: &[i64]) -> StampGuard {
        let mut guard = StampGuard::default();
        for lead in leads_ms {
            assert!(guard.is_plausible(lead * MS), "{lead} ms");
        }
        guard
    }

    #[test]
    fn refuses_a_single_unit_from_the_future_and_goes_on() {
        let mut guard = guard_after(&[200, 180, 240]);
        assert!(!guard.is_plausible(10_000 * MS));
        assert!(guard.has_just_strayed());
        assert!(guard.is_plausible(210 * MS));
        assert!(!guard.has_just_strayed());
    }

    #[test]
    fn accepts_uneven_senders_and_the_rush_after_a_stall() {
        guard_after(&[200, 700, 200, -1_800, -900, 600, 200]);
    }

    #[test]
    fn follows_a_sender_that_really_moved_but_never_into_the_far_future() {
        for (lead_ms, is_followed) in [(2_000, true), (10_000, false)] {
            let mut guard = guard_after(&[200]);
            let accepted = (0..200).filter(|_| guard.is_plausible(lead_ms * MS));
            assert_eq!(accepted.count() > 0, is_followed, "{lead_ms} ms");
        }
        assert!(!StampGuard::default().is_plausible(10_000 * MS));
    }

    #[test]
    fn never_climbs_above_the_longest_lead_in_small_steps() {
        let mut guard = StampGuard::default();
        for lead_ns in (0..20).map(|n| n * MAX_JUMP_NS / 2) {
            assert_eq!(guard.is_plausible(lead_ns), lead_ns <= MAX_LEAD_NS);
        }
    }
}
