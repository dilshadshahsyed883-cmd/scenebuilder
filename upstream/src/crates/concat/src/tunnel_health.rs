// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded loopback polling-health probe, independently testable without the GUI.
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

const IO_TIMEOUT: Duration = Duration::from_millis(800);
// Official component responses are bounded to 24 KiB; allow HTTP headers too.
const MAX_HEALTH_RESPONSE: usize = 32 * 1024;

/// The component HTTP status is only the snapshot retrieval result.
/// Interpret its typed status separately, never as authorization evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PollHealth { Healthy, Degraded, Unknown }

impl PollHealth {
    pub(super) fn display(self) -> (bool, &'static str) {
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
pub(super) fn poll_health_at(address: SocketAddr) -> PollHealth {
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
    use std::thread;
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

}
