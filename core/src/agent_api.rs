//! The agent service API that owns the session database.
//!
//! The running agent server holds the database, so `reap` must not write the
//! archive flag into it directly: a concurrent writer can corrupt the store.
//! The V2 API exposes archiving as `PATCH /api/session/{id}` with the service
//! password the server writes to its config directory. The endpoint is plain
//! HTTP on the loopback interface, so a request over `TcpStream` keeps an HTTP
//! client and its TLS stack out of the core.

use crate::error::{Error, Result};
use crate::session;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct AgentApi {
    /// `host:port` of the loopback endpoint.
    authority: String,
    password: String,
}

impl AgentApi {
    /// Build a client from the configured base URL and the service config the
    /// agent server writes. A missing password is a configuration error, not a
    /// silent no-op: the caller reports it once and keeps the conversations.
    pub fn load(base_url: &str, service_config: &Path) -> Result<Self> {
        let authority = base_url
            .strip_prefix("http://")
            .ok_or_else(|| Error::message("ROOKERY_AGENT_API must be a plain http:// URL"))?
            .trim_end_matches('/')
            .to_string();
        if authority.is_empty() || authority.contains('/') || authority.contains('?') {
            return Err(Error::message(
                "ROOKERY_AGENT_API must name only a host and port",
            ));
        }
        let body = fs::read_to_string(service_config).map_err(|err| {
            Error::message(format!(
                "cannot read the agent service config '{}': {err}",
                service_config.display()
            ))
        })?;
        let document: serde_json::Value = serde_json::from_str(&body).map_err(|err| {
            Error::message(format!(
                "cannot parse the agent service config '{}': {err}",
                service_config.display()
            ))
        })?;
        let password = document
            .get("password")
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                Error::message(format!(
                    "the agent service config '{}' carries no password",
                    service_config.display()
                ))
            })?
            .to_string();
        Ok(Self {
            authority,
            password,
        })
    }

    /// Archive one conversation. An archived session keeps its history but no
    /// longer counts as live activity for its directory.
    pub fn archive(&self, session_id: &str) -> Result<()> {
        if !session::valid_id(session_id) {
            return Err(Error::message(format!(
                "unexpected session id '{session_id}'"
            )));
        }
        let mut stream = TcpStream::connect(&self.authority)
            .map_err(|err| Error::message(format!("agent API connect failed: {err}")))?;
        let _ = stream.set_read_timeout(Some(TIMEOUT));
        let _ = stream.set_write_timeout(Some(TIMEOUT));
        let body = r#"{"archived":true}"#;
        let authorization = base64(format!("opencode:{}", self.password).as_bytes());
        let request = format!(
            "PATCH /api/session/{session_id} HTTP/1.1\r\n\
             Host: {}\r\n\
             Authorization: Basic {authorization}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\
             \r\n\
             {body}",
            self.authority,
            body.len()
        );
        stream
            .write_all(request.as_bytes())
            .map_err(|err| Error::message(format!("agent API write failed: {err}")))?;
        let mut response = Vec::new();
        stream
            .read_to_end(&mut response)
            .map_err(|err| Error::message(format!("agent API read failed: {err}")))?;
        let head = String::from_utf8_lossy(&response);
        let status = head.lines().next().unwrap_or_default();
        let code = status
            .split_whitespace()
            .nth(1)
            .and_then(|value| value.parse::<u16>().ok())
            .ok_or_else(|| Error::message("agent API answered without a status code"))?;
        if (200..300).contains(&code) {
            Ok(())
        } else {
            Err(Error::message(format!("agent API answered {code}")))
        }
    }
}

/// Standard base64 with padding, used only for the HTTP Basic credentials.
fn base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let first = chunk[0];
        let second = *chunk.get(1).unwrap_or(&0);
        let third = *chunk.get(2).unwrap_or(&0);
        let bits = u32::from(first) << 16 | u32::from(second) << 8 | u32::from(third);
        out.push(TABLE[(bits >> 18) as usize & 63] as char);
        out.push(TABLE[(bits >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(bits >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[bits as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read};
    use std::net::TcpListener;
    use std::thread;

    fn service_config(dir: &Path, password: &str) -> std::path::PathBuf {
        let path = dir.join("service-prod.json");
        fs::write(&path, format!(r#"{{"password":"{password}"}}"#)).unwrap();
        path
    }

    #[test]
    fn base64_matches_the_reference_vectors() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("opencode:secret", "b3BlbmNvZGU6c2VjcmV0"),
        ] {
            assert_eq!(base64(input.as_bytes()), expected, "input: {input}");
        }
    }

    #[test]
    fn archive_sends_a_patch_with_basic_auth() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        let config = service_config(dir.path(), "secret");
        let received = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(value) = line.strip_prefix("Content-Length: ") {
                    content_length = value.trim().parse().unwrap();
                }
                request.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).unwrap();
            request.push_str(&String::from_utf8(body).unwrap());
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
            request
        });
        let api = AgentApi::load(&format!("http://127.0.0.1:{port}"), &config).unwrap();
        let handle = thread::spawn(move || api.archive("ses_dead"));
        let request = received.join().unwrap();
        handle.join().unwrap().unwrap();
        assert!(request.starts_with("PATCH /api/session/ses_dead HTTP/1.1\r\n"));
        assert!(request.contains("Authorization: Basic b3BlbmNvZGU6c2VjcmV0\r\n"));
        assert!(request.ends_with(r#"{"archived":true}"#));
    }

    #[test]
    fn load_rejects_a_missing_password() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service-prod.json");
        fs::write(&path, "{}").unwrap();
        let error = AgentApi::load("http://127.0.0.1:1", &path).unwrap_err();
        assert!(error.to_string().contains("carries no password"));
    }

    #[test]
    fn load_rejects_a_non_http_url() {
        let dir = tempfile::tempdir().unwrap();
        let config = service_config(dir.path(), "secret");
        let error = AgentApi::load("https://127.0.0.1:4096", &config).unwrap_err();
        assert!(error.to_string().contains("plain http://"));
    }
}
