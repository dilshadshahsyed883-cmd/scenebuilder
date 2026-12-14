// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! Concat for AI agents: a Model Context Protocol server over standard
//! input and output, shipped inside the app as `concat --mcp`.
//!
//! It is a thin adapter, and deliberately so. Every tool is a
//! [`concat_api::Request`] - a method of the API, or one of its edit
//! commands - and its argument schema is cut out of the schema `schemars`
//! generates from those types ([`schema`]), so an edit means here exactly
//! what it means in the window, over JSON-RPC and over gRPC, and a field
//! added to a command reaches agents on the next build with nothing
//! written for it here. What this crate owns is the protocol
//! ([`protocol`]), the choice of tools and what an agent is told about
//! them ([`tools`]), a compact reading of a project for an agent's context
//! ([`summary`]), and where requests go ([`backend`]): the window's own
//! server when the Automation page has it on, or an API in this process
//! when it does not.

// Large native-command JSON schemas require a deeper macro expansion limit.
#![recursion_limit = "256"]

pub mod backend;
pub mod capabilities;
mod headless_production;
mod filesystem;
mod hyperframes;
mod powershell;
pub mod protocol;
pub mod production;
pub mod schema;
pub mod summary;
pub mod tools;

pub use backend::{Backend, Headless, Mode, Window};

/// Captures a time-synchronised HyperFrames HTML frame for the native monitor.
pub fn hyperframes_preview_frame(
    project_root: &str,
    time: f64,
    width: u32,
    height: u32,
    transform: serde_json::Value,
) -> Result<Vec<u8>, concat_api::ApiError> {
    hyperframes::preview_frame(project_root, time, width, height, transform)
}

/// Captures a native-monitor frame on the open project's exact frame-rate grid.
pub fn hyperframes_preview_frame_at_rate(
    project_root: &str,
    time: f64,
    frame_rate: f64,
    width: u32,
    height: u32,
    transform: serde_json::Value,
) -> Result<Vec<u8>, concat_api::ApiError> {
    hyperframes::preview_frame_at_rate(project_root, time, frame_rate, width, height, transform)
}

/// Captures one manifest-bound composition for the native monitor.
pub fn hyperframes_preview_composition_frame_at_rate(
    project_root: &str,
    composition_id: &str,
    time: f64,
    frame_rate: f64,
    width: u32,
    height: u32,
    transform: serde_json::Value,
) -> Result<Vec<u8>, concat_api::ApiError> {
    hyperframes::preview_frame_for_composition_at_rate(
        project_root, composition_id, time, frame_rate, width, height, transform
    )
}

/// Current revision of the project-local HyperFrames preview sources.
pub fn hyperframes_preview_revision(project_root: &str) -> Result<u64, concat_api::ApiError> {
    hyperframes::preview_revision(project_root)
}

/// Forces the next capture to reload after the monitor detects a source edit.
pub fn hyperframes_preview_invalidate(project_root: &str) {
    hyperframes::preview_invalidate(project_root);
}

/// Run all cleanup owners for one project without touching another project's processes.
pub fn project_closed(path:&str)->Result<(),String>{
    let mut errors=Vec::new();
    if let Err(error)=hyperframes::project_closed(path){errors.push(error.message);}
    if let Err(error)=powershell::project_closed(path){errors.push(error.message);}
    if errors.is_empty(){Ok(())}else{Err(format!("Project process cleanup incomplete: {}",errors.join("; ")))}
}

/// Check for active work that must not be silently interrupted by project deletion.
pub fn prepare_project_delete(path:&str)->Result<(),String>{
    hyperframes::prepare_project_delete(path).map_err(|e|e.message)?;
    powershell::prepare_project_delete(path).map_err(|e|e.message)?;
    Ok(())
}

/// Stop every process tree owned by this MCP process.
pub fn shutdown()->Result<(),String>{
    let mut errors=Vec::new();
    if let Err(error)=hyperframes::shutdown(){errors.push(error.message);}
    if let Err(error)=powershell::shutdown(){errors.push(error.message);}
    if errors.is_empty(){Ok(())}else{Err(format!("MCP-owned process cleanup incomplete: {}",errors.join("; ")))}
}


/// Serves MCP on standard input and output until the client closes its
/// end, through the backend `mode` picks. Logs to standard error, which
/// MCP clients show as the server's log; standard output carries nothing
/// but protocol.
pub fn run(mode: Mode) -> Result<(), String> {
    let backend = backend::open(mode)?;
    eprintln!("concat mcp: serving through {}", backend.describe());
    protocol::serve(
        std::io::BufReader::new(std::io::stdin()),
        std::io::stdout(),
        backend,
    );
    // EOF is the MCP process-lifetime boundary. Reap every job-owned browser,
    // renderer and PowerShell child before returning from the executable.
    shutdown()?;
    Ok(())
}
