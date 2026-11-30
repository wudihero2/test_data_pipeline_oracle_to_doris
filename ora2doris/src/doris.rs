//! Doris Stream Load over a hand-written HTTP/1.1 chunked PUT.
//!
//! * One HTTP chunk per buffer (~1 MB). reqwest's blocking body cuts streams into 8 KB
//!   chunks, which made Doris's tail 2-3x slower in the earlier benchmark.
//! * `Expect: 100-continue`: Doris begins the transaction (label check, FE redirect) before
//!   we send a byte, so a label that is already loaded is skipped without touching Oracle,
//!   and an FE URL (8030) is followed to the BE it redirects to.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::Value;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone)]
pub struct Target {
    pub url: String,
    pub user: String,
    pub password: String,
    pub headers: Vec<(String, String)>,
}

pub enum Begin {
    /// Doris accepted the headers; stream the body.
    Ready(Session),
    /// This label was already committed (e.g. an Airflow retry): nothing to do.
    AlreadyLoaded(Value),
}

pub struct Session {
    sock: TcpStream,
    pub url: String,
}

fn base64(s: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::new();
    for c in s.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            o.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    o
}

struct Resp {
    status: u16,
    location: Option<String>,
    body: Vec<u8>,
}

fn read_head(r: &mut BufReader<&TcpStream>) -> Result<(u16, Option<String>, Option<usize>, bool), BoxError> {
    let mut line = String::new();
    r.read_line(&mut line)?;
    let status: u16 = line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| format!("bad HTTP status line {line:?}"))?;
    let (mut loc, mut clen, mut chunked) = (None, None, false);
    loop {
        line.clear();
        r.read_line(&mut line)?;
        let l = line.trim();
        if l.is_empty() {
            break;
        }
        let (k, v) = l.split_once(':').unwrap_or((l, ""));
        match k.trim().to_ascii_lowercase().as_str() {
            "location" => loc = Some(v.trim().to_string()),
            "content-length" => clen = v.trim().parse().ok(),
            "transfer-encoding" => chunked = v.to_ascii_lowercase().contains("chunked"),
            _ => {}
        }
    }
    Ok((status, loc, clen, chunked))
}

fn read_body(r: &mut BufReader<&TcpStream>, clen: Option<usize>, chunked: bool) -> Result<Vec<u8>, BoxError> {
    let mut body = Vec::new();
    if chunked {
        let mut line = String::new();
        loop {
            line.clear();
            r.read_line(&mut line)?;
            let n = usize::from_str_radix(line.trim(), 16)?;
            if n == 0 {
                break;
            }
            let s = body.len();
            body.resize(s + n + 2, 0);
            r.read_exact(&mut body[s..])?;
            body.truncate(s + n);
        }
    } else if let Some(n) = clen {
        body.resize(n, 0);
        r.read_exact(&mut body)?;
    } else {
        r.read_to_end(&mut body)?;
    }
    Ok(body)
}

/// Reads one final response (skipping any 1xx).
fn read_response(sock: &TcpStream) -> Result<Resp, BoxError> {
    let mut r = BufReader::new(sock);
    loop {
        let (status, location, clen, chunked) = read_head(&mut r)?;
        if (100..200).contains(&status) {
            continue;
        }
        let body = read_body(&mut r, clen, chunked)?;
        return Ok(Resp { status, location, body });
    }
}

pub fn begin(t: &Target) -> Result<Begin, BoxError> {
    let mut url = t.url.clone();
    for _ in 0..4 {
        let rest = url.strip_prefix("http://").ok_or("Doris URL must start with http://")?;
        let (hostport, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        // FE redirects to http://user:pass@be:8040/...; credentials go in our own header
        let hostport = hostport.rsplit_once('@').map_or(hostport, |(_, h)| h);
        let sock = TcpStream::connect(hostport)?;
        sock.set_nodelay(true)?;
        let mut head = format!(
            "PUT {path} HTTP/1.1\r\nHost: {hostport}\r\nAuthorization: Basic {}\r\nTransfer-Encoding: chunked\r\nExpect: 100-continue\r\nConnection: close\r\n",
            base64(format!("{}:{}", t.user, t.password).as_bytes())
        );
        // Doris 4.1 ignores the `label` header of a chunked stream load (uses a random UUID,
        // so retries load twice) unless a group_commit header is present. Off = normal load.
        if !t.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("group_commit")) {
            head.push_str("group_commit: off_mode\r\n");
        }
        // Build memtables on the receiving BE instead of shipping rows to the tablet BEs:
        // -26% load time, -30% BE CPU in our tests (Doris 2.1+, ignored by older versions).
        if !t.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("memtable_on_sink_node")) {
            head.push_str("memtable_on_sink_node: true\r\n");
        }
        for (k, v) in &t.headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        (&sock).write_all(head.as_bytes())?;

        // Wait for "100 Continue" (or an early final answer). If the server says nothing for
        // a while it is allowed to expect the body anyway (RFC 9110), so then just send it.
        sock.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut r = BufReader::new(&sock);
        let first = read_head(&mut r);
        sock.set_read_timeout(None)?;
        match first {
            Ok((100, ..)) => return Ok(Begin::Ready(Session { sock, url })),
            Ok((s @ (301 | 302 | 307 | 308), Some(loc), clen, chunked)) => {
                let _ = read_body(&mut r, clen, chunked);
                let _ = s;
                url = loc;
                continue;
            }
            Ok((status, _, clen, chunked)) => {
                let body = read_body(&mut r, clen, chunked)?;
                let v: Value = serde_json::from_slice(&body).map_err(|_| format!("HTTP {status}: {}", String::from_utf8_lossy(&body)))?;
                if v["Status"] == "Label Already Exists" && v["ExistingJobStatus"] == "FINISHED" {
                    return Ok(Begin::AlreadyLoaded(v));
                }
                return Err(format!("stream load rejected: {v}").into());
            }
            Err(e) => {
                let timeout = e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                    matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
                });
                if timeout {
                    return Ok(Begin::Ready(Session { sock, url }));
                }
                return Err(e);
            }
        }
    }
    Err("too many redirects".into())
}

impl Session {
    #[inline]
    pub fn send(&mut self, chunk: &[u8]) -> std::io::Result<()> {
        if chunk.is_empty() {
            return Ok(());
        }
        let mut hdr = [0u8; 20];
        let n = {
            let mut c = std::io::Cursor::new(&mut hdr[..]);
            write!(c, "{:x}\r\n", chunk.len())?;
            c.position() as usize
        };
        self.sock.write_all(&hdr[..n])?;
        self.sock.write_all(chunk)?;
        self.sock.write_all(b"\r\n")
    }

    /// Ends the body and returns Doris's JSON result (Status must be "Success").
    pub fn finish(mut self) -> Result<Value, BoxError> {
        self.sock.write_all(b"0\r\n\r\n")?;
        let r = read_response(&self.sock)?;
        let v: Value = serde_json::from_slice(&r.body)
            .map_err(|_| format!("HTTP {}: {}", r.status, String::from_utf8_lossy(&r.body)))?;
        let _ = r.location;
        if v["Status"] != "Success" && v["Status"] != "Publish Timeout" {
            return Err(format!("stream load failed: {v}").into());
        }
        Ok(v)
    }
}
