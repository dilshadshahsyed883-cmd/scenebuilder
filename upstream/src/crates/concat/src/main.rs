// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer and Concat contributors

//! The editor window as a program: what a desktop or an iPhone launches.
//! Everything is in the library; see `lib.rs`.

// Hide the console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod launch;

use launch::Launch;


/// One GUI instance only: two Scene Builders on one export fight over the
/// manifest and resurrect stale media references. A second launch exits.
struct SingleInstanceLock(std::path::PathBuf);
impl Drop for SingleInstanceLock {
    fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
}
fn acquire_single_instance_lock() -> Option<SingleInstanceLock> {
    let path = std::env::temp_dir().join("SceneBuilder-single-instance.lock");
    for _ in 0..2 {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                use std::io::Write;
                let _ = writeln!(file, "{}", std::process::id());
                return Some(SingleInstanceLock(path));
            }
            Err(_) => {
                let alive = std::fs::read_to_string(&path).ok()
                    .and_then(|text| text.trim().parse::<u32>().ok())
                    .map(|pid| {
                        #[cfg(windows)]
                        {
                            std::process::Command::new("tasklist")
                                .args(["/FI", &format!("PID eq {pid}"), "/NH"])
                                .output()
                                .map(|out| String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()))
                                .unwrap_or(false)
                        }
                        #[cfg(not(windows))]
                        { let _ = pid; false }
                    })
                    .unwrap_or(false);
                if alive { return None; }
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    None
}

fn main() -> Result<(), slint::PlatformError> {
    // First of all, so that even `--version` says where it crashed if it
    // does: v0.2.7-rc.4's Windows on ARM build died there with nothing
    // but an exit code (#326). It writes to standard error until the log
    // opens, and to both after.
    concat_host::crash::catch();
    let launch = launch::parse(std::env::args_os().skip(1));
    // Before the log, the GPU and the window: all this proves is that the
    // executable and the libraries it links were loaded, and it should
    // prove nothing else. A write that fails - a closed pipe, a GUI build
    // with no standard output - is not a reason to panic.
    if launch == Ok(Launch::Version) {
        use std::io::Write;
        let _ = writeln!(
            std::io::stdout(),
            "concat {} (source {}; contract concat-cuda-hybrid-v1/2)",
            env!("CARGO_PKG_VERSION"),
            env!("BUILD_SOURCE_SHA")
        );
        return Ok(());
    }
    // Before the log and the window too: what this proves is that whisper's
    // CPU kernels load on this CPU, and nothing else should be in the way.
    if launch == Ok(Launch::WhisperCpu) {
        use std::io::Write;
        let cpu = concat_speech::transcribe::cpu_backend().map_err(slint::PlatformError::Other)?;
        let _ = writeln!(std::io::stdout(), "whisper runs on {cpu}");
        return Ok(());
    }
    // An agent's MCP server: no window, no GPU, and standard output kept
    // for the protocol alone. The engine's log goes to standard error,
    // which the agent's client shows; not to a file, where every agent
    // session would push one of the window's own logs out of the folder.
    if let Ok(Launch::Mcp(mode)) = launch {
        let mode = mode
            .or_else(|| {
                std::env::var("CONCAT_MCP_MODE")
                    .ok()
                    .and_then(|word| concat_mcp::Mode::parse(&word))
            })
            .unwrap_or_default();
        let _ = concat_host::logs::open_console(None);
        return concat::run_mcp(mode).map_err(|error| {
            log::error!("mcp: {error}");
            slint::PlatformError::Other(error)
        });
    }
    if launch == Ok(Launch::ChatGptHeadless) {
        let _ = concat_host::logs::open_console(None);
        return concat::run_chatgpt_headless().map_err(|error| {
            log::error!("headless tunnel: {error}");
            slint::PlatformError::Other(error)
        });
    }
    // A desktop's console is its standard error, which a packaged build
    // has wired to nowhere; hence the file underneath it.
    concat::open_logging(None);
    // A failure here is the one this binary would otherwise swallow: with
    // no console, the runtime's "Error: ..." on standard error is lost.
    // https://github.com/jub0t/Concat/issues/135
    let launch = launch
        .map_err(slint::PlatformError::Other)
        .inspect_err(concat::report_startup_failure)?;
    match launch {
        Launch::Normal(project) => {
            let Some(_lock) = acquire_single_instance_lock() else {
                log::warn!("Scene Builder is already running; second instance exits");
                return Ok(());
            };
            concat::run_with_project(project).inspect_err(concat::report_startup_failure)
        }
        // Logged and returned, never put up in a dialog: a smoke run is a
        // machine's, and a modal box with nobody to press OK would hang it
        // rather than fail it. Returning the error exits non-zero.
        Launch::Smoke => concat::smoke().inspect_err(|error| {
            log::error!("smoke: could not start: {error}");
        }),
        // Answered above, before the log was opened.
        Launch::Version | Launch::WhisperCpu | Launch::Mcp(_) | Launch::ChatGptHeadless => Ok(()),
    }
}
