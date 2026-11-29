// SPDX-License-Identifier: AGPL-3.0-or-later
//! Owns an explicitly started OpenAI tunnel-client. No network listener is
//! exposed beyond loopback, no runtime credentials are persisted or logged,
//! and no shell or downloaded executable is implicitly trusted.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_secs(2);
const IO_TIMEOUT: Duration = Duration::from_millis(800);
const START_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_RESTARTS: u8 = 3;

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
    pub fn start(&mut self, binary: &str, id: &str, key: String, address: SocketAddr, token: &str, config_dir: &Path) -> Result<(), String> {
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
            binary, id: id.to_owned(), key, address, token: token.to_owned(), command, run_dir,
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
        *state = Status { active, ready, message: message.into() };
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
}

impl Drop for Launch {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.run_dir); }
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
            .arg("--allow-remote-ui=false")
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
    let mut failures = 0;
    loop {
        if stopped(&stop, Duration::ZERO) { break; }
        let health_file = settings.run_dir.join("health-url");
        let _ = std::fs::remove_file(&health_file);
        let mut child = match settings.spawn() {
            Ok(child) => child,
            Err(_) => {
                set(&status, false, false, "Tunnel client could not start; verify the executable path");
                return;
            }
        };
        let start = Instant::now();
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
            let ready = std::fs::read_to_string(&health_file).ok()
                .and_then(|url| health_addr(&url)).is_some_and(ready_at);
            if ready {
                ever_ready = true;
                if start.elapsed() > Duration::from_secs(60) { failures = 0; }
                set(&status, true, true, "Tunnel ready — authorize and test in ChatGPT");
            } else if ever_ready {
                set(&status, true, false, "Reconnecting — waiting for tunnel readiness");
            } else if start.elapsed() >= START_TIMEOUT {
                set(&status, true, false, "Not ready — check tunnel ID, runtime key and network");
            } else {
                set(&status, true, false, "Connecting to OpenAI tunnel...");
            }
        }
        failures += 1;
        if failures >= MAX_RESTARTS {
            set(&status, false, false, "Tunnel stopped after repeated exits; check official client, key and tunnel permissions");
            return;
        }
        set(&status, true, false, "Tunnel exited — retrying connection");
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
    let mut line = String::new();
    // Bound the response; only the HTTP status line is needed.
    use std::io::Read;
    BufReader::new(stream).take(256).read_line(&mut line).is_ok()
        && line.split_ascii_whitespace().nth(1) == Some("200")
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn validates_tunnel_id_and_quotes_windows_path() {
        assert!(valid_id("tunnel_0123ab"));
        assert!(!valid_id("tunnel_"));
        assert!(!valid_id("tunnel_test --other"));
        assert_eq!(mcp_command(Path::new(r"C:\Program Files\Concat\concat.exe")).unwrap(),
            "\"C:\\\\Program Files\\\\Concat\\\\concat.exe\" --mcp live");
    }
}
