//! Read SRT statistics for input and output status on their session workers.
//! A caller connects to a remote address. A listener accepts incoming peers.
//! SRT carries packets over UDP and retransmits losses inside a latency window.

use bme_core::SrtLinkStatus;
use gstreamer as gst;
use gstreamer::prelude::*;

#[derive(Clone, Copy)]
/// Media direction selects the packet counters independently of who connected.
pub enum Side {
    Sender,
    Receiver,
}

impl Side {
    fn counters(self) -> [&'static str; 3] {
        match self {
            Self::Sender => [
                "packets-sent-lost",
                "packets-retransmitted",
                "packets-sent-dropped",
            ],
            Self::Receiver => [
                "packets-received-lost",
                "packets-received-retransmitted",
                "packets-received-dropped",
            ],
        }
    }
}

/// Return `None` before a usable `stats` structure or `rtt-ms` is available
/// (for example, before handshake completes). Packet counters are cumulative
/// over the current connection. For listeners each field is the largest value
/// across peers, so the fields may describe different peers. Called on the
/// ingest and destination session threads; reads local element properties only.
pub fn read(element: &gst::Element, side: Side) -> Option<SrtLinkStatus> {
    let stats = element.property::<Option<gst::Structure>>("stats")?;
    // A listener has one entry for each peer, and a caller has its own at the top.
    let Ok(peers) = stats.get::<gst::glib::ValueArray>("callers") else {
        return connection(&stats, side);
    };
    let peers = peers.iter().filter_map(|peer| {
        let peer = peer.get::<gst::Structure>().ok()?;
        connection(&peer, side)
    });
    peers.reduce(worst)
}

fn connection(stats: &gst::StructureRef, side: Side) -> Option<SrtLinkStatus> {
    let count = |name: &str| stats.get::<i32>(name).map_or(0, |n| n.max(0) as u64);
    let [lost, retransmitted, dropped] = side.counters();
    Some(SrtLinkStatus {
        rtt_ms: stats.get::<f64>("rtt-ms").ok()?,
        latency_ms: count("negotiated-latency-ms") as u32,
        packets_lost: count(lost),
        packets_retransmitted: count(retransmitted),
        packets_dropped: count(dropped),
    })
}

fn worst(a: SrtLinkStatus, b: SrtLinkStatus) -> SrtLinkStatus {
    SrtLinkStatus {
        rtt_ms: a.rtt_ms.max(b.rtt_ms),
        latency_ms: a.latency_ms.max(b.latency_ms),
        packets_lost: a.packets_lost.max(b.packets_lost),
        packets_retransmitted: a.packets_retransmitted.max(b.packets_retransmitted),
        packets_dropped: a.packets_dropped.max(b.packets_dropped),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_the_counters_of_its_own_side() {
        gst::init().unwrap();
        let stats = gst::Structure::builder("application/x-srt-statistics")
            .field("rtt-ms", 12.5f64)
            .field("negotiated-latency-ms", 300i32)
            .field("packets-sent-lost", 7i32)
            .field("packets-received-lost", 3i32)
            .field("packets-received-dropped", 1i32)
            .build();
        let sent = connection(&stats, Side::Sender).unwrap();
        assert_eq!((sent.packets_lost, sent.packets_dropped), (7, 0));
        let received = connection(&stats, Side::Receiver).unwrap();
        assert_eq!((received.packets_lost, received.packets_dropped), (3, 1));
        assert_eq!((received.rtt_ms, received.latency_ms), (12.5, 300));
        let nobody = gst::Structure::new_empty("application/x-srt-statistics");
        assert_eq!(connection(&nobody, Side::Sender), None);
    }
}
