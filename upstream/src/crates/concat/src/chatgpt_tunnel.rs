// SPDX-License-Identifier: AGPL-3.0-or-later
//! Owns an explicitly started OpenAI tunnel-client. No network listener is
//! exposed beyond loopback; saved connection profiles use Windows Credential Manager,
//! never plaintext settings or logs,
//! and no shell or downloaded executable is implicitly trusted.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_secs(2);
const IO_TIMEOUT: Duration = Duration::from_millis(800);
const START_TIMEOUT: Duration = Duration::from_secs(60);
const RECOVERY_TIMEOUT: Duration = Duration::from_secs(120);
const STABLE_READY: Duration = Duration::from_secs(60);
const MAX_RESTARTS: u8 = 3;
#[path = "tunnel_health.rs"]
mod health;
use health::{PollHealth, poll_health_at};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub active: bool,
    pub ready: bool,
    pub message: String,
}

pub struct Tunnel {
    status: Arc<Mutex<Status>>,
    worker: Option<JoinHandle<()>>,
    stop: Option<mpsc::Sender<()>>,
    saved: Option<SavedProfile>,
    detached: Mutex<Option<Child>>,
}

impl Default for Tunnel {
    fn default() -> Self {
        Self { status: Arc::default(), worker: None, stop: None, saved: saved_profile::read(), detached: Mutex::new(None) }
    }
}

/// One replacement record keeps the tunnel ID and its key associated.
#[derive(serde::Serialize, serde::Deserialize)]
struct SavedProfile {
    binary: String,
    id: String,
    key: Option<String>,
    #[serde(default)]
    headless: bool,
}

fn selected_saved_key(entered: &str, id: &str, saved: Option<&SavedProfile>) -> Option<String> {
    if !entered.trim().is_empty() {
        Some(entered.trim().to_owned())
    } else {
        saved.filter(|profile| profile.id == id).and_then(|profile| profile.key.clone())
    }
}

mod saved_profile {
    use super::SavedProfile;

    #[cfg(not(windows))]
    pub(super) fn read() -> Option<SavedProfile> { None }

    #[cfg(not(windows))]
    pub(super) fn write(_: &SavedProfile) -> Result<(), String> {
        Err("Saved ChatGPT profiles require Windows Credential Manager".into())
    }

    #[cfg(windows)]
    mod windows {
        use super::SavedProfile;
        use std::{ffi::c_void, ptr};
        const MAX_BLOB: usize = 2560;
        type Wide = *mut u16;
        #[repr(C)]
        struct Credential {
            flags: u32, kind: u32, target: Wide, comment: Wide,
            last_written: [u32; 2], blob_size: u32, blob: *mut u8,
            persist: u32, attribute_count: u32, attributes: *mut c_void,
            target_alias: Wide, user: Wide,
        }
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn CredWriteW(credential: *const Credential, flags: u32) -> i32;
            fn CredReadW(target: *const u16, kind: u32, flags: u32, credential: *mut *mut Credential) -> i32;
            fn CredFree(buffer: *mut c_void);
        }
        fn target() -> Vec<u16> {
            "app.concat.editor/ChatGPTTunnel".encode_utf16().chain(std::iter::once(0)).collect()
        }
        pub(in crate::chatgpt_tunnel) fn write(profile: &SavedProfile) -> Result<(), String> {
            let mut bytes = serde_json::to_vec(profile).map_err(|_| "Cannot encode ChatGPT profile")?;
            if bytes.len() > MAX_BLOB {
                bytes.fill(0);
                return Err("ChatGPT connection profile exceeds Windows credential size limit".into());
            }
            let mut name = target();
            let mut user: Vec<u16> = "ChatGPT".encode_utf16().chain(std::iter::once(0)).collect();
            let credential = Credential {
                flags: 0, kind: 1, target: name.as_mut_ptr(), comment: ptr::null_mut(),
                last_written: [0; 2], blob_size: bytes.len() as u32, blob: bytes.as_mut_ptr(),
                persist: 2, attribute_count: 0, attributes: ptr::null_mut(),
                target_alias: ptr::null_mut(), user: user.as_mut_ptr(),
            };
            let ok = unsafe { CredWriteW(&credential, 0) };
            bytes.fill(0);
            if ok != 0 { Ok(()) } else { Err("Windows Credential Manager could not save the ChatGPT profile".into()) }
        }
        pub(in crate::chatgpt_tunnel) fn read() -> Option<SavedProfile> {
            let mut raw: *mut Credential = ptr::null_mut();
            let name = target();
            if unsafe { CredReadW(name.as_ptr(), 1, 0, &mut raw) } == 0 || raw.is_null() { return None; }
            unsafe {
                let c = &*raw;
                let profile = if c.blob_size > 0 && c.blob_size as usize <= MAX_BLOB && !c.blob.is_null() {
                    serde_json::from_slice(std::slice::from_raw_parts(c.blob, c.blob_size as usize)).ok()
                } else { None };
                CredFree(raw.cast());
                profile
            }
        }
    }
    #[cfg(windows)]
    pub(super) use windows::{read, write};
}

impl Tunnel {
    pub fn saved_binary(&self) -> String {
        self.saved.as_ref().map(|p| p.binary.clone()).unwrap_or_else(Self::suggested_binary)
    }
    pub fn saved_id(&self) -> &str {
        self.saved.as_ref().map(|p| p.id.as_str()).unwrap_or_default()
    }
    pub fn has_saved_key(&self) -> bool {
        self.saved.as_ref().is_some_and(|p| p.key.is_some())
    }
    pub fn saved_headless(&self) -> bool {
        self.saved.as_ref().is_some_and(|p| p.headless)
    }
    pub fn status(&self) -> Status {
        let local = self.status.lock().map(|s| s.clone()).unwrap_or_default();
        if local.active { return local; }
        #[cfg(windows)]
        if let Some(status) = windows_process::headless_status(self.saved_id()) { return status; }
        if let Ok(mut pending) = self.detached.lock() {
            if let Some(child) = pending.as_mut() {
                if matches!(child.try_wait(), Ok(None)) {
                    return Status { active: true, ready: false, message: "Starting independent Headless tunnel…".into() };
                }
                *pending = None;
                return Status { active: false, ready: false, message: "Headless supervisor exited; check connection details".into() };
            }
        }
        local
    }

    pub fn suggested_binary() -> String {
        std::env::current_exe().ok().and_then(|p| p.parent().map(|dir| dir.join("tunnel-client.exe")))
            .filter(|p| p.is_file()).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// No implicit reconnect after an explicit stop, a revoked local grant
    /// or a changed Automation endpoint. The runtime's own retry mechanism
    /// handles network loss; unexpected process exit gets bounded retries.
    pub fn start(&mut self, binary: &str, id: &str, key: String, address: SocketAddr, token: &str, config_dir: &Path, grant: Arc<std::sync::atomic::AtomicU64>) -> Result<(), String> {
        self.start_mode(binary, id, key, config_dir, Some((address, token, grant)))
    }

    fn start_mode(&mut self, binary: &str, id: &str, key: String, config_dir: &Path,
        live: Option<(SocketAddr, &str, Arc<std::sync::atomic::AtomicU64>)>) -> Result<(), String> {
        if self.status().active {
            return Err("A ChatGPT tunnel is already running".into());
        }
        self.stop();
        if !cfg!(windows) {
            return Err("Built-in ChatGPT tunnel management is available on Windows".into());
        }
        if live.as_ref().is_some_and(|(address, token, _)| !address.ip().is_loopback() || token.is_empty()) {
            return Err("Enable authenticated loopback Automation and Live AI editing first".into());
        }
        let (profile, binary, key, exe) = self.prepare_profile(binary, id, key, live.is_none())?;
        let id = profile.id.clone();
        let command = mcp_command(&exe, live.is_none())?;
        let nonce = concat_server::mint_token().map_err(|_| "Cannot allocate tunnel runtime directory")?;
        let run_dir = config_dir.join(format!("chatgpt-tunnel-{nonce}"));
        std::fs::create_dir(&run_dir).map_err(|_| "Cannot create tunnel runtime directory")?;
        let config = run_dir.join("config.yaml");
        if std::fs::write(&config, "config_version: 1\n").is_err() {
            let _ = std::fs::remove_dir_all(&run_dir);
            return Err("Cannot write isolated tunnel configuration".into());
        }
        if let Err(error) = saved_profile::write(&profile) {
            let _ = std::fs::remove_dir_all(&run_dir);
            return Err(error);
        }
        self.saved = Some(profile);
        let settings = Launch {
            binary, id: id.to_owned(), key, command, run_dir,
            live: live.map(|(address, token, grant)| (address, token.to_owned(), grant)),
        };
        let (send, receive) = mpsc::channel();
        let status = Arc::clone(&self.status);
        set(&status, true, false, "Connecting to OpenAI tunnel...");
        match thread::Builder::new().name("concat chatgpt tunnel".into()).spawn(move || supervise(settings, receive, status)) {
            Ok(worker) => {
                self.worker = Some(worker);
                self.stop = Some(send);
                Ok(())
            }
            Err(_) => {
                set(&self.status, false, false, "Unable to start tunnel supervisor");
                Err("Unable to start tunnel supervisor".into())
            }
        }
    }

    fn prepare_profile(&self, binary: &str, id: &str, key: String, headless: bool)
        -> Result<(SavedProfile, PathBuf, String, PathBuf), String> {
        let binary = PathBuf::from(binary.trim());
        if !binary.is_absolute() || !binary.is_file() {
            return Err("Select the absolute path to the official tunnel-client.exe".into());
        }
        let binary = binary.canonicalize().map_err(|_| "Cannot resolve tunnel-client executable")?;
        let id = id.trim();
        if !valid_id(id) {
            return Err("Enter a valid OpenAI tunnel ID (tunnel_...)".into());
        }
        let remembered_key = selected_saved_key(&key, id, self.saved.as_ref());
        // Environment-only credentials are not copied into the vault.
        let key = remembered_key.clone().unwrap_or_else(|| std::env::var("CONTROL_PLANE_API_KEY").unwrap_or_default());
        if key.trim().is_empty() || key.contains(['\r', '\n', '\0']) || key.starts_with("env:") || key.starts_with("file:") {
            return Err("Enter a valid OpenAI runtime API key".into());
        }
        let exe = std::env::current_exe().map_err(|_| "Cannot locate Concat executable")?;
        if exe.canonicalize().ok().as_ref() == Some(&binary) {
            return Err("Select OpenAI tunnel-client.exe, not Concat.exe".into());
        }
        let profile = SavedProfile {
            binary: binary.to_string_lossy().into_owned(), id: id.to_owned(),
            key: remembered_key, headless,
        };
        Ok((profile, binary, key, exe))
    }

    /// Connect starts a separate supervisor; dropping the GUI does not
    /// terminate it. Only explicit Disconnect signals the named stop event.
    pub fn start_detached(&mut self, binary: &str, id: &str, key: String) -> Result<(), String> {
        #[cfg(not(windows))]
        { let _ = (binary, id, key); return Err("Headless tunnel management requires Windows".into()); }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            if self.status().active { return Err("Disconnect the current ChatGPT tunnel first".into()); }
            self.stop();
            let (profile, _, _, exe) = self.prepare_profile(binary, id, key, true)?;
            // Avoid replacing the saved profile when this ID is already owned.
            let claim = windows_process::claim(&profile.id).map_err(|_| "Tunnel is already managed by another process")?;
            saved_profile::write(&profile)?;
            self.saved = Some(profile);
            drop(claim);
            let child = Command::new(exe).arg("--chatgpt-headless")
                .creation_flags(0x08000000)
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
                .spawn().map_err(|_| "Unable to start independent Headless supervisor")?;
            *self.detached.get_mut().map_err(|_| "Headless state unavailable")? = Some(child);
            Ok(())
        }
    }

    pub fn disconnect(&mut self) {
        #[cfg(windows)]
        let signalled = windows_process::stop_headless(self.saved_id());
        #[cfg(windows)]
        if let Ok(pending) = self.detached.get_mut() {
            if let Some(mut child) = pending.take() {
                if !signalled {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
        self.stop();
    }

    /// Stop the current transport and wait for Windows to release the
    /// old tunnel claim before starting the opposite mode. Never overlap
    /// the detached supervisor and the new Live runtime.
    pub fn stop_for_switch(&mut self) -> Result<(), String> {
        let id = self.saved_id().to_owned();
        self.disconnect();
        #[cfg(windows)]
        {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if !self.status().active && windows_process::claim(&id).is_ok() {
                    return Ok(());
                }
                if Instant::now() >= deadline {
                    return Err("Previous ChatGPT tunnel is still stopping; retry the mode switch".into());
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
        #[cfg(not(windows))]
        { let _ = id; Ok(()) }
    }

    pub fn stop(&mut self) {
        if let Some(stop) = self.stop.take() { let _ = stop.send(()); }
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
        set(&self.status, false, false, "Disconnected");
    }
}

/// Explicitly launched separate process; no GUI, local live grant or GUI
/// shutdown dependency. The existing OS job owns and cleans up descendants.
pub(crate) fn run_saved_headless() -> Result<(), String> {
    let mut tunnel = Tunnel::default();
    let binary = tunnel.saved_binary();
    let id = tunnel.saved_id().to_owned();
    if id.is_empty() {
        return Err("Save a ChatGPT connection profile in Concat Settings first".into());
    }
    let dirs = concat_host::AppDirs::locate().map_err(|_| "Cannot locate Concat configuration")?;
    std::fs::create_dir_all(&dirs.config).map_err(|_| "Cannot create Concat configuration directory")?;
    tunnel.start_mode(&binary, &id, String::new(), &dirs.config, None)?;
    // Keep the stop sender alive while the supervisor runs.
    if let Some(worker) = tunnel.worker.take() {
        worker.join().map_err(|_| "Headless tunnel supervisor stopped unexpectedly")?;
    }
    let status = tunnel.status();
    if status.message == "Disconnected" || status.message == "Headless tunnel stopped" { Ok(()) }
    else { Err(status.message) }
}

impl Drop for Tunnel {
    fn drop(&mut self) { self.stop(); }
}

fn set(status: &Mutex<Status>, active: bool, ready: bool, message: &str) {
    if let Ok(mut state) = status.lock() {
        let next = Status { active, ready, message: message.into() };
        if *state != next {
            // All messages are fixed local strings. Never log the runtime key,
            // tunnel ID, raw health JSON, command arguments or tool payloads.
            log::info!("ChatGPT tunnel: {}", next.message);
            *state = next;
        }
    }
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("tunnel_").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.len() <= 128 && suffix.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    })
}

fn mcp_command(exe: &Path, headless: bool) -> Result<String, String> {
    let path = exe.to_str().ok_or("Concat path is not valid Unicode")?;
    // The tunnel client parses a command string into argv, not a shell.
    // The official parser consumes a backslash escape inside double
    // quotes. Escape every backslash to preserve Windows and UNC paths.
    if path.contains(['"', '\r', '\n', '\0', '$', '\x60']) {
        return Err("Concat path contains unsupported command characters".into());
    }
    let mode = if headless { "headless" } else { "live" };
    Ok(format!("\"{}\" --mcp {mode}", path.replace('\\', "\\\\")))
}

struct Launch {
    binary: PathBuf,
    id: String,
    key: String,
    command: String,
    run_dir: PathBuf,
    live: Option<(SocketAddr, String, Arc<std::sync::atomic::AtomicU64>)>,
}

impl Drop for Launch {
    fn drop(&mut self) {
        // Once the owned supervisor is gone, write authority must not
        // survive its failure. A previously revoked grant stays revoked.
        self.downgrade_live();
        let _ = std::fs::remove_dir_all(&self.run_dir);
    }
}

impl Launch {
    fn downgrade_live(&self) {
        if let Some((_, _, grant)) = &self.live {
            crate::host::downgrade_live_access(grant);
        }
    }

    fn spawn(&self) -> std::io::Result<Child> {
        let mut cmd = Command::new(&self.binary);
        // Isolate inherited configuration and unrelated API credentials.
        cmd.env_clear();
        for name in ["SystemRoot", "WINDIR", "PATH", "TEMP", "TMP", "USERPROFILE",
            "APPDATA", "LOCALAPPDATA", "PROGRAMDATA", "HOMEDRIVE", "HOMEPATH",
            "USERNAME", "COMSPEC", "PATHEXT", "OS", "PROCESSOR_ARCHITECTURE",
            "NUMBER_OF_PROCESSORS"] {
            if let Some(value) = std::env::var_os(name) { cmd.env(name, value); }
        }
        if let Some((address, token, _)) = &self.live {
            cmd.env("CONCAT_API_ADDRESS", address.to_string())
                .env("CONCAT_API_TOKEN", token);
        }
        cmd.env("CONTROL_PLANE_API_KEY", &self.key)
            .arg("run").arg("--config").arg(self.run_dir.join("config.yaml"))
            .arg("--control-plane.tunnel-id").arg(&self.id)
            .arg("--mcp.command").arg(&self.command)
            .arg("--mcp.max-concurrent-requests=1")
            .arg("--health.listen-addr=127.0.0.1:0")
            .arg("--health.url-file").arg(self.run_dir.join("health-url"))
            .arg("--mcp.stdio-failure-policy=restart")
            // Health/UI is confined to loopback; remote UI is off by default.
            // Avoid full-edition-only UI flags in the portable runtime.
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        cmd.spawn()
    }
}

fn stopped(stop: &mpsc::Receiver<()>, delay: Duration) -> bool {
    !matches!(stop.recv_timeout(delay), Err(mpsc::RecvTimeoutError::Timeout))
}

fn supervise(settings: Launch, stop: mpsc::Receiver<()>, status: Arc<Mutex<Status>>) {
    // Prevent two Concat-managed clients for the same ID in the same
    // Windows logon session. This is an OS handle, not a stale lock file.
    #[cfg(windows)]
    let _claim = match windows_process::claim(&settings.id) {
        Ok(claim) => claim,
        Err(_) => {
            set(&status, false, false, "Tunnel already managed by another Concat window, or Windows could not reserve it");
            return;
        }
    };
    #[cfg(windows)]
    let external = if settings.live.is_none() {
        match windows_process::HeadlessEvents::new(&settings.id) {
            Ok(events) => Some(events),
            Err(_) => { set(&status, false, false, "Headless control could not start"); return; }
        }
    } else { None };
    let should_stop = |delay| {
        let local = stopped(&stop, delay);
        #[cfg(windows)]
        if external.as_ref().is_some_and(|e| e.stopping()) { return true; }
        local
    };
    let mut failures = 0;
    loop {
        if should_stop(Duration::ZERO) { break; }
        let health_file = settings.run_dir.join("health-url");
        let _ = std::fs::remove_file(&health_file);
        #[cfg(windows)]
        let job = match windows_process::Job::new() {
            Ok(job) => job,
            Err(_) => {
                set(&status, false, false, "Windows process cleanup could not be initialized");
                return;
            }
        };
        let mut child = match settings.spawn() {
            Ok(child) => child,
            Err(_) => {
                set(&status, false, false, "Tunnel client could not start; verify the executable path");
                return;
            }
        };
        // Attach immediately. If the OS refuses, stop the child instead
        // of running a tunnel whose lifetime cannot be controlled.
        #[cfg(windows)]
        if job.attach(&child).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            set(&status, false, false, "Windows could not contain the tunnel process; connection stopped");
            return;
        }
        let mut not_ready_since = Instant::now();
        let mut ready_since = None;
        let mut ever_ready = false;
        loop {
            if should_stop(POLL) {
                let _ = child.kill();
                let _ = child.wait();
                set(&status, false, false, "Disconnected");
                return;
            }
            match child.try_wait() {
                Ok(Some(_)) => break,
                Err(_) => { let _ = child.kill(); let _ = child.wait(); break; }
                Ok(None) => {}
            }
            let address = std::fs::read_to_string(&health_file).ok()
                .and_then(|url| health_addr(&url));
            let ready = address.is_some_and(ready_at);
            if ready {
                ever_ready = true;
                not_ready_since = Instant::now();
                // Local startup readiness is not proof of successful cloud polling.
                // The official runtime owns network retry/backoff; a degraded poll
                // alone must not kill an active MCP operation or replay its request.
                let polling = address.map(poll_health_at).unwrap_or(PollHealth::Unknown);
                if polling == PollHealth::Healthy {
                    let since = ready_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= STABLE_READY { failures = 0; }
                } else {
                    ready_since = None;
                }
                let (confirmed, message) = polling.display();
                #[cfg(windows)]
                if let Some(events) = &external { events.ready(confirmed); }
                set(&status, true, confirmed, message);
            } else {
                #[cfg(windows)]
                if let Some(events) = &external { events.ready(false); }
                ready_since = None;
                let limit = if ever_ready { RECOVERY_TIMEOUT } else { START_TIMEOUT };
                if not_ready_since.elapsed() >= limit {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                if ever_ready {
                    set(&status, true, false, "Reconnecting — waiting for tunnel readiness");
                } else {
                    set(&status, true, false, "Connecting to OpenAI tunnel...");
                }
            }
        }
        // Closing the job kills remaining descendants before retry.
        #[cfg(windows)]
        drop(job);
        // A replacement transport must invalidate queued requests while
        // preserving the user's explicitly selected access level.
        #[cfg(windows)]
        if let Some(events) = &external { events.ready(false); }
        // Rotate the generation on transport replacement without requiring a
        // second user click; queued edits from the old generation still fail.
        if let Some((_, _, grant)) = &settings.live {
            use std::sync::atomic::Ordering;
            let _ = grant.fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                Some((state & !3).wrapping_add(4) | crate::host::live_level(state))
            });
        }
        failures += 1;
        if failures >= MAX_RESTARTS {
            set(&status, false, false, "Tunnel stopped after repeated exits; check official client, key and tunnel permissions");
            return;
        }
        set(&status, true, false, "Tunnel exited or stayed unready — retrying connection");
        if should_stop(Duration::from_secs(5 * u64::from(failures))) { break; }
    }
    set(&status, false, false, "Disconnected");
}

fn health_addr(value: &str) -> Option<SocketAddr> {
    let authority = value.trim().strip_prefix("http://")?.trim_end_matches('/');
    let address: SocketAddr = authority.parse().ok()?;
    (address.ip().is_loopback() && address.port() != 0).then_some(address)
}

fn ready_at(address: SocketAddr) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&address, IO_TIMEOUT) else { return false };
    if stream.set_read_timeout(Some(IO_TIMEOUT)).is_err() || stream.set_write_timeout(Some(IO_TIMEOUT)).is_err() {
        return false;
    }
    if write!(stream, "GET /readyz HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n").is_err() {
        return false;
    }
    // A slow or malformed local endpoint must not block Disconnect:
    // use an overall deadline, not a timeout that resets for every byte.
    let deadline = Instant::now() + IO_TIMEOUT;
    let mut line = Vec::with_capacity(128);
    while line.len() < 256 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || stream.set_read_timeout(Some(remaining)).is_err() { return false; }
        let mut byte = [0u8; 1];
        if stream.read_exact(&mut byte).is_err() { return false; }
        line.push(byte[0]);
        if byte[0] == b'\n' {
            let Ok(line) = std::str::from_utf8(&line) else { return false };
            let mut words = line.split_ascii_whitespace();
            return matches!(words.next(), Some("HTTP/1.0" | "HTTP/1.1")) && words.next() == Some("200");
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    #[test]
    fn accepts_only_loopback_health_urls() {
        assert!(health_addr("http://127.0.0.1:4321\n").is_some());
        assert!(health_addr("http://[::1]:4321/").is_some());
        for value in ["https://127.0.0.1:80", "http://10.0.0.2:80", "http://localhost:80", "http://127.0.0.1:0", "http://127.0.0.1:80/evil"] {
            assert!(health_addr(value).is_none(), "{value}");
        }
    }
    #[test]
    fn readiness_requires_http_200() {
        for (code, expected) in [(200, true), (503, false)] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
                let mut request = String::new();
                BufReader::new(&mut socket).read_line(&mut request).unwrap();
                assert!(request.starts_with("GET /readyz "));
                write!(socket, "HTTP/1.1 {code} Test\r\nContent-Length: 0\r\n\r\n").unwrap();
            });
            assert_eq!(ready_at(address), expected);
            server.join().unwrap();
        }
    }
    #[test]
    fn legacy_profile_defaults_to_live_and_headless_round_trips() {
        let old: SavedProfile = serde_json::from_str(r#"{"binary":"client.exe","id":"tunnel_test","key":null}"#).unwrap();
        assert!(!old.headless);
        let profile = SavedProfile { headless: true, ..old };
        let decoded: SavedProfile = serde_json::from_slice(&serde_json::to_vec(&profile).unwrap()).unwrap();
        assert!(decoded.headless);
    }
    #[test]
    fn saved_profile_reuses_only_matching_id_and_new_key_replaces_old() {
        let profile = SavedProfile { binary: "client.exe".into(), id: "tunnel_old".into(), key: Some("old-key".into()), headless: false };
        assert_eq!(selected_saved_key("", "tunnel_old", Some(&profile)).as_deref(), Some("old-key"));
        assert_eq!(selected_saved_key("new-key", "tunnel_old", Some(&profile)).as_deref(), Some("new-key"));
        assert_eq!(selected_saved_key("new-key", "tunnel_new", Some(&profile)).as_deref(), Some("new-key"));
        assert!(selected_saved_key("", "tunnel_new", Some(&profile)).is_none());
        let encoded = serde_json::to_vec(&profile).unwrap();
        let decoded: SavedProfile = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded.id, "tunnel_old");
        assert_eq!(decoded.key.as_deref(), Some("old-key"));
    }
    #[test]
    fn headless_command_is_explicit_and_does_not_fall_back_to_live() {
        assert_eq!(mcp_command(Path::new("concat.exe"), true).unwrap(), "\"concat.exe\" --mcp headless");
    }
    #[test]
    fn renamed_windows_executable_supports_both_mcp_modes() {
        let exe = Path::new(r"C:\Program Files\SceneBuilder\SceneBuilder.exe");
        assert_eq!(mcp_command(exe, false).unwrap(),
            "\"C:\\\\Program Files\\\\SceneBuilder\\\\SceneBuilder.exe\" --mcp live");
        assert_eq!(mcp_command(exe, true).unwrap(),
            "\"C:\\\\Program Files\\\\SceneBuilder\\\\SceneBuilder.exe\" --mcp headless");
    }
    #[test]
    fn validates_tunnel_id_and_quotes_windows_path() {
        assert!(valid_id("tunnel_0123ab"));
        assert!(!valid_id("tunnel_"));
        assert!(!valid_id("tunnel_test --other"));
        assert_eq!(mcp_command(Path::new(r"C:\Program Files\Concat\concat.exe"), false).unwrap(),
            "\"C:\\\\Program Files\\\\Concat\\\\concat.exe\" --mcp live");
    }
}

/// Windows kernel-owned process containment and an instance claim. The
/// handles are not inherited by child processes; closing the job kills
/// the attached runtime and its descendants, including on editor crash.
#[cfg(windows)]
mod windows_process {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::ptr;
    use sha2::{Digest, Sha256};

    type Handle = *mut c_void;

    #[repr(C)]
    struct BasicLimits {
        per_process_user_time: i64,
        per_job_user_time: i64,
        limit_flags: u32,
        minimum_working_set: usize,
        maximum_working_set: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }
    #[repr(C)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io_counters: [u64; 6],
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMutexW(attributes: *const c_void, initial_owner: i32, name: *const u16) -> Handle;
        fn GetLastError() -> u32;
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(job: Handle, class: i32, info: *const c_void, length: u32) -> i32;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
        fn CreateEventW(attributes: *const c_void, manual_reset: i32, initial_state: i32, name: *const u16) -> Handle;
        fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> Handle;
        fn SetEvent(event: Handle) -> i32;
        fn ResetEvent(event: Handle) -> i32;
        fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
    }

    pub(super) struct Owned(Handle);
    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: this is a valid handle uniquely owned by this wrapper.
            unsafe { CloseHandle(self.0); }
        }
    }

    pub(super) fn claim(id: &str) -> io::Result<Owned> {
        let name = format!("Local\\Concat.ChatGPT.{:x}", Sha256::digest(id.as_bytes()));
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: nul-terminated name lives through the call, attributes
        // null means no inheritance. Capture last error immediately.
        let (handle, error) = unsafe {
            let handle = CreateMutexW(ptr::null(), 0, wide.as_ptr());
            (handle, GetLastError())
        };
        if handle.is_null() { return Err(io::Error::from_raw_os_error(error as i32)); }
        let owned = Owned(handle);
        if error == 183 { // ERROR_ALREADY_EXISTS
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Tunnel already reserved"));
        }
        Ok(owned)
    }

    fn event_name(id: &str, suffix: &str) -> Vec<u16> {
        format!("Local\\Concat.ChatGPT.Headless.{:x}.{suffix}", Sha256::digest(id.as_bytes()))
            .encode_utf16().chain(std::iter::once(0)).collect()
    }
    fn open_event(id: &str, suffix: &str, access: u32) -> Option<Owned> {
        if id.is_empty() { return None; }
        let name = event_name(id, suffix);
        let raw = unsafe { OpenEventW(access, 0, name.as_ptr()) };
        (!raw.is_null()).then(|| Owned(raw))
    }
    fn create_event(id: &str, suffix: &str) -> io::Result<Owned> {
        let name = event_name(id, suffix);
        let raw = unsafe { CreateEventW(ptr::null(), 1, 0, name.as_ptr()) };
        if raw.is_null() { Err(io::Error::last_os_error()) } else { Ok(Owned(raw)) }
    }
    const SYNCHRONIZE: u32 = 0x00100000;
    const EVENT_MODIFY_STATE: u32 = 2;
    fn signalled(event: &Owned) -> bool { unsafe { WaitForSingleObject(event.0, 0) == 0 } }

    pub(super) struct HeadlessEvents { stop: Owned, ready: Owned }
    impl HeadlessEvents {
        pub(super) fn new(id: &str) -> io::Result<Self> {
            Ok(Self { stop: create_event(id, "stop")?, ready: create_event(id, "ready")? })
        }
        pub(super) fn stopping(&self) -> bool { signalled(&self.stop) }
        pub(super) fn ready(&self, ready: bool) {
            unsafe { if ready { SetEvent(self.ready.0); } else { ResetEvent(self.ready.0); } }
        }
    }
    pub(super) fn headless_status(id: &str) -> Option<super::Status> {
        let stop = open_event(id, "stop", SYNCHRONIZE)?;
        let stopping = signalled(&stop);
        let ready = !stopping && open_event(id, "ready", SYNCHRONIZE).as_ref().is_some_and(signalled);
        Some(super::Status { active: true, ready, message: if stopping { "Stopping Headless tunnel…" }
            else if ready { "Headless tunnel connected" } else { "Headless tunnel connecting / reconnecting" }.into() })
    }
    pub(super) fn stop_headless(id: &str) -> bool {
        open_event(id, "stop", EVENT_MODIFY_STATE).is_some_and(|event| unsafe { SetEvent(event.0) != 0 })
    }

    pub(super) struct Job(Owned);
    impl Job {
        pub(super) fn new() -> io::Result<Self> {
            // SAFETY: null attributes/name create an unnamed, noninherited job.
            let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if handle.is_null() { return Err(io::Error::last_os_error()); }
            let owned = Owned(handle);
            // SAFETY: this C-layout structure contains only integers.
            let mut limits: ExtendedLimits = unsafe { std::mem::zeroed() };
            limits.basic.limit_flags = 0x00002000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            // SAFETY: valid job handle and structure with correct byte length.
            let ok = unsafe { SetInformationJobObject(
                owned.0, 9, // JobObjectExtendedLimitInformation
                (&limits as *const ExtendedLimits).cast(),
                std::mem::size_of::<ExtendedLimits>() as u32,
            ) };
            if ok == 0 { return Err(io::Error::last_os_error()); }
            Ok(Self(owned))
        }
        pub(super) fn attach(&self, child: &Child) -> io::Result<()> {
            // SAFETY: both handles are valid for the lifetime of this call.
            let ok = unsafe { AssignProcessToJobObject(self.0.0, child.as_raw_handle().cast()) };
            if ok == 0 { return Err(io::Error::last_os_error()); }
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn tunnel_claim_blocks_duplicate_until_released() {
            let id = format!("tunnel_test_{}", std::process::id());
            let first = claim(&id).unwrap();
            assert!(claim(&id).is_err());
            drop(first);
            assert!(claim(&id).is_ok());
        }
        #[test]
        fn headless_events_report_readiness_and_explicit_stop() {
            let id = format!("tunnel_events_test_{}", std::process::id());
            assert!(headless_status(&id).is_none());
            let events = HeadlessEvents::new(&id).unwrap();
            assert!(!headless_status(&id).unwrap().ready);
            events.ready(true);
            assert!(headless_status(&id).unwrap().ready);
            assert!(stop_headless(&id));
            assert!(events.stopping());
            assert!(!headless_status(&id).unwrap().ready);
            drop(events);
            assert!(headless_status(&id).is_none());
        }
        #[test]
        fn job_close_terminates_owned_child() {
            let job = Job::new().unwrap();
            let mut child = std::process::Command::new("cmd.exe")
                .args(["/D", "/C", "ping -n 60 127.0.0.1 > nul"])
                .spawn().unwrap();
            if let Err(error) = job.attach(&child) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("job assignment failed: {error}");
            }
            drop(job);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if child.try_wait().unwrap().is_some() { break; }
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("job did not terminate its child");
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}
