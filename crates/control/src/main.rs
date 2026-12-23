use std::process::ExitCode;

use bme_control::{ContingencyCommand, DestinationAction};
use bme_core::ContingencyMode;
use serde_json::json;

fn main() -> ExitCode {
    let api_surface = json!({
        "service": "bme-control",
        "version": env!("CARGO_PKG_VERSION"),
        "endpoints": [
            "GET /api/v1/programs",
            "POST /api/v1/programs/{id}/start",
            "POST /api/v1/programs/{id}/stop",
            "POST /api/v1/programs/{id}/contingency",
            "POST /api/v1/programs/{id}/destinations/{dest_id}/{action}",
            "PATCH /api/v1/programs/{id}/audio/matrix",
            "GET /metrics",
            "WS /api/v1/events"
        ],
        "sample_contingency": ContingencyCommand { mode: ContingencyMode::Auto },
        "sample_destination_action": DestinationAction::Reconnect,
    });
    println!("{api_surface}");
    ExitCode::SUCCESS
}
