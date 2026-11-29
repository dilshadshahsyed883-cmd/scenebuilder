//! Isolated source-only test for the exact desktop tunnel health implementation.
//! This target needs only serde_json and no native editor or FFmpeg linkage.
#[path = "../../concat/src/tunnel_health.rs"]
mod health;
