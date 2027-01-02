//! Run a continuous program from SRT or DeckLink input. A frozen frame or
//! a standby image (slate) can cover input loss. Each used video profile
//! feeds one or more independent SRT or RTMP connections.
//! Start with [`engine::Engine`] for the worker and pipeline lifetimes.

pub mod api;
pub mod engine;
mod settings;
mod srt_link;
#[cfg(test)]
mod stopwatch;

mod input {
    pub(crate) mod ingest;
    pub(crate) mod input_clock;
    pub(crate) mod psi;
    pub(crate) mod servo;
    pub(crate) mod stamp_guard;
}

mod program {
    pub(crate) mod absent_tracks;
    pub(crate) mod av_sync;
    pub(crate) mod card;
    pub(crate) mod clock;
    pub(crate) mod contingency;
    pub(crate) mod encoder;
    pub(crate) mod mixer;
    pub(crate) mod picture_switch;
    pub(crate) mod pipeline;
    pub(crate) mod shared_audio;
    pub(crate) mod timeline;
}

mod output {
    pub(crate) mod destination;
    pub(crate) mod enhanced_flv;
    pub(crate) mod fanout;
    pub(crate) mod hevc_flv;
    pub(crate) mod output_meter;
    pub(crate) mod ts_mux;
}

mod state {
    pub(crate) mod mapping_store;
    pub mod run_record;
    pub(crate) mod state_file;
    pub(crate) mod stop_store;
}

pub use settings::ensure_supported;
pub use state::run_record;
