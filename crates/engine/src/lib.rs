//! Live program engine: SRT or DeckLink ingest, slate contingency, one encode per profile,
//! and isolated SRT/RTMP destinations.

// Entry and orchestration
pub mod api;
mod clock;
pub mod engine;

// Ingest and clock
mod ingest;
mod input_clock;
mod psi;
mod servo;
mod srt_link;
mod stamp_guard;

// Program and DSP
mod absent_tracks;
mod av_sync;
mod contingency;
mod encoder;
mod mixer;
mod program;
mod timeline;

// Fan-out and delivery
mod destination;
mod enhanced_flv;
mod fanout;
mod hevc_flv;
mod output_meter;

// Persistence
mod mapping_store;
pub mod run_record;
mod state_file;
mod stop_store;

// Settings
mod settings;
pub use settings::ensure_supported;
