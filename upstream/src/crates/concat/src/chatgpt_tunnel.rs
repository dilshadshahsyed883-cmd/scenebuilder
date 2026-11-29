// SPDX-License-Identifier: AGPL-3.0-or-later
//! Owns an explicitly started OpenAI tunnel-client. No network listener is
//! exposed beyond loopback, no runtime credentials are persisted or logged,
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
// Official component responses are bounded to 24 KiB; allow HTTP headers too.
const MAX_HEALTH_RESPONSE: usize = 32 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub active: bool,
    pub ready: bool,
    pub message: String,
}

#[derive(Default)]
pub struct Tunnel {
    status: Arc<Mutex<Status>>,
    worker: Option<JoinHandle<()>>,
    stop: Option<mpsc::Sender<()>>,
}

impl Tunnel {
    pub fn status(&self) -> Status {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn suggested_binary() -> String {
        std::env::current_exe().ok().and_then(|p| p.parent().map(|dir| dir.join("tunnel-client.exe")))
            .filter(|p| p.is_file()).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// No implicit reconnect after an explicit stop, a revoked local grant
    /// or a changed Automation endpoint. The runtime's own retry mechanism
    /// handles network loss; unexpected process exit gets bounded retries.
    pub fn start(&mut self, binary: &str, id: &str, key: String, address: SocketAddr, token: &str, config_dir: &Path, grant: Arc<std::sync::atomic::AtomicU64>) -> Result<(), String> {
        if self.status().active {
            return Err("A ChatGPT tunnel is already running".into());
        }
        self.stop();
        if !cfg!(windows) {
            return Err("Built-in ChatGPT tunnel management is available on Windows".into());
        }
        if !address.ip().is_loopback() || token.is_empty() {
            return Err("Enable authenticated loopback Automation and Live AI editing first".into());
        }
        let binary = PathBuf::from(binary.trim());
        if !binary.is_absolute() || !binary.is_file() {
            return Err("Select the absolute path to the official tunnel-client.exe".into());
        }
        let binary = binary.canonicalize().map_err(|_| "Cannot resolve tunnel-client executable")?;
        let id = id.trim();
        if !valid_id(id) {
            return Err("Enter a valid OpenAI tunnel ID (tunnel_...)".into());
        }
        let key = if key.trim().is_empty() {
            std::env::var("CONTROL_PLANE_API_KEY").unwrap_or_default()
        } else { key };
        if key.trim().is_empty() || key.contains(['\r', '\n', '\0']) || key.starts_with("env:") || key.starts_with("file:") {
            return Err("Enter a valid OpenAI runtime API key".into());
        }
        let exe = std::env::current_exe().map_err(|_| "Cannot locate Concat executable")?;
        if exe.canonicalize().ok().as_ref() == Some(&binary) {
            return Err("Select OpenAI tunnel-client.exe, not Concat.exe".into());
        }
        let command = mcp_command(&exe)?;
        let nonce = concat_server::mint_token().map_err(|_| "Cannot allocate tunnel runtime directory")?;
        let run_dir = config_dir.join(format!("chatgpt-tunnel-{nonce}"));
        std::fs::create_dir(&run_dir).map_err(|_| "Cannot create tunnel runtime directory")?;
        let config = run_dir.join("config.yaml");
        if std::fs::write(&config, "config_version: 1\n").is_err() {
            let _ = std::fs::remove_dir_all(&run_dir);
            return Err("Cannot write isolated tunnel configuration".into());
        }
        let settings = Launch {
            binary, id: id.to_owned(), key, address, token: token.to_owned(), command, run_dir, grant,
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

    pub fn stop(&mut self) {
        if let Some(stop) = self.stop.take() { let _ = stop.send(()); }
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
        set(&self.status, false, false, "Disconnected");
    }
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

fn mcp_command(exe: &Path) -> Result<String, String> {
    let path = exe.to_str().ok_or("Concat path is not valid Unicode")?;
    // The tunnel client parses a command string into argv, not a shell.
    // The official parser consumes a backslash escape inside double
    // quotes. Escape every backslash to preserve Windows and UNC paths.
    if path.contains(['"', '\r', '\n', '\0', '$', '\x60']) {
        return Err("Concat path contains unsupported command characters".into());
    }
    Ok(format!("\"{}\" --mcp live", path.replace('\\', "\\\\")))
}

struct Launch {
    binary: PathBuf,
    id: String,
    key: String,
    address: SocketAddr,
    token: String,
    command: String,
    run_dir: PathBuf,
    grant: Arc<std::sync::atomic::AtomicU64>,
}

impl Drop for Launch {
    fn drop(&mut self) {
        // Once the owned supervisor is gone, write authority must not
        // survive its failure. A previously revoked grant stays revoked.
        crate::host::downgrade_live_access(&self.grant);
        let _ = std::fs::remove_dir_all(&self.run_dir);
    }
}

impl Launch {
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
        cmd.env("CONTROL_PLANE_API_KEY", &self.key)
            .env("CONCAT_API_ADDRESS", self.address.to_string())
            .env("CONCAT_API_TOKEN", &self.token)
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
    let mut failures = 0;
    loop {
        if stopped(&stop, Duration::ZERO) { break; }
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
            if stopped(&stop, POLL) {
                let _ = child.kill();
                let _ = child.wait();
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
                set(&status, true, confirmed, message);
            } else {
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
        // A replacement stdio process must not inherit write authority for
        // requests queued under the previous transport. Read access remains;
        // the user can explicitly enable editing again after recovery.
        crate::host::downgrade_live_access(&settings.grant);
        failures += 1;
        if failures >= MAX_RESTARTS {
            set(&status, false, false, "Tunnel stopped after repeated exits; check official client, key and tunnel permissions");
            return;
        }
        set(&status, true, false, "Tunnel exited or stayed unready — retrying connection");
        if stopped(&stop, Duration::from_secs(5 * u64::from(failures))) { break; }
    }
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

/// The component HTTP status is only the snapshot retrieval result.
/// Interpret its typed status separately, never as authorization evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollHealth { Healthy, Degraded, Unknown }

impl PollHealth {
    fn display(self) -> (bool, &'static str) {
        match self {
            Self::Healthy => (true, "Local tunnel ready; OpenAI polling reports healthy — test in ChatGPT"),
            Self::Degraded => (false, "Local tunnel ready; OpenAI polling degraded — client retrying"),
            Self::Unknown => (false, "Local tunnel ready; OpenAI polling unverified — test in ChatGPT"),
        }
    }
}

fn parse_poll_health(body: &[u8]) -> PollHealth {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return PollHealth::Unknown;
    };
    if value["schema_version"].as_u64() != Some(1)
        || value["component"].as_str() != Some("control-plane") {
        return PollHealth::Unknown;
    }
    match value["status"].as_str() {
        Some("ok") => PollHealth::Healthy,
        Some("degraded") => PollHealth::Degraded,
        _ => PollHealth::Unknown,
    }
}

/// Bounded loopback-only component query. HTTP/1.0 requests a close-delimited
/// response (no HTTP/1.1 chunk decoding needed). Unsupported older clients,
/// incomplete or oversized replies and unknown schema versions remain unknown.
fn poll_health_at(address: SocketAddr) -> PollHealth {
    if !address.ip().is_loopback() { return PollHealth::Unknown; }
    let Ok(mut stream) = TcpStream::connect_timeout(&address, IO_TIMEOUT) else { return PollHealth::Unknown };
    if stream.set_write_timeout(Some(IO_TIMEOUT)).is_err()
        || write!(stream, "GET /health/control-plane HTTP/1.0\r\nHost: {address}\r\nConnection: close\r\n\r\n").is_err() {
        return PollHealth::Unknown;
    }
    let deadline = Instant::now() + IO_TIMEOUT;
    let mut response = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || stream.set_read_timeout(Some(remaining)).is_err() { return PollHealth::Unknown; }
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) if response.len() + n <= MAX_HEALTH_RESPONSE => response.extend_from_slice(&buf[..n]),
            _ => return PollHealth::Unknown,
        }
    }
    let Some(split) = response.windows(4).position(|w| w == b"\r\n\r\n") else { return PollHealth::Unknown };
    let Ok(headers) = std::str::from_utf8(&response[..split]) else { return PollHealth::Unknown };
    let mut lines = headers.split("\r\n");
    let Some(line) = lines.next() else { return PollHealth::Unknown };
    let mut words = line.split_ascii_whitespace();
    if !matches!(words.next(), Some("HTTP/1.0" | "HTTP/1.1")) || words.next() != Some("200") {
        return PollHealth::Unknown;
    }
    let body = &response[split + 4..];
    for header in lines {
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("Transfer-Encoding") { return PollHealth::Unknown; }
            if name.eq_ignore_ascii_case("Content-Length")
                && value.trim().parse::<usize>().ok() != Some(body.len()) {
                return PollHealth::Unknown;
            }
        }
    }
    parse_poll_health(body)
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
    fn polling_health_is_distinct_from_local_readiness() {
        for (status, expected) in [
            ("ok", PollHealth::Healthy), ("degraded", PollHealth::Degraded),
            ("unknown", PollHealth::Unknown), ("disabled", PollHealth::Unknown),
            ("future", PollHealth::Unknown),
        ] {
            let body = serde_json::json!({"schema_version":1,"component":"control-plane","status":status});
            assert_eq!(parse_poll_health(body.to_string().as_bytes()), expected);
            assert_eq!(expected.display().0, expected == PollHealth::Healthy);
        }
        assert_eq!(parse_poll_health(br#"{"schema_version":2,"component":"control-plane","status":"ok"}"#), PollHealth::Unknown);
        assert_eq!(parse_poll_health(br#"{"schema_version":1,"component":"mcp","status":"ok"}"#), PollHealth::Unknown);
        assert_eq!(parse_poll_health(b"invalid"), PollHealth::Unknown);
    }

    #[test]
    fn polling_probe_checks_component_status_not_http_success() {
        for (code, status, expected) in [
            (200, "ok", PollHealth::Healthy),
            (200, "degraded", PollHealth::Degraded),
            (404, "ok", PollHealth::Unknown),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
                let mut request = BufReader::new(&mut socket);
                let mut line = String::new();
                request.read_line(&mut line).unwrap();
                assert!(line.starts_with("GET /health/control-plane "));
                // Consume all headers before closing the test connection.
                loop {
                    line.clear();
                    if request.read_line(&mut line).unwrap() == 0 || line == "\r\n" { break; }
                }
                let body = serde_json::json!({"schema_version":1,"component":"control-plane","status":status}).to_string();
                write!(socket, "HTTP/1.0 {code} Test\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            });
            assert_eq!(poll_health_at(address), expected);
            server.join().unwrap();
        }
    }

    #[test]
    fn validates_tunnel_id_and_quotes_windows_path() {
        assert!(valid_id("tunnel_0123ab"));
        assert!(!valid_id("tunnel_"));
        assert!(!valid_id("tunnel_test --other"));
        assert_eq!(mcp_command(Path::new(r"C:\Program Files\Concat\concat.exe")).unwrap(),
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
