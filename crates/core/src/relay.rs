//! Sends the log through a public message relay, only when the user asks.
//!
//! Everything is derived from one random "log code" made on the user's PC. The
//! log is compressed and encrypted before it leaves the device, so the relay
//! only sees scrambled text on an unguessable topic. The relay forgets
//! messages after about 12 hours.

use crate::handover::{MAX_LOG, recent};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const SERVER: &str = "https://ntfy.sh";
/// The relay's limit is 4096 bytes per message.
const CHUNK: usize = 3800;
const MAX_CHUNKS: usize = 40;

/// The secret shared between the user's devices and whoever helps them.
/// Deliberately not `Debug`, so it cannot end up in a log.
#[derive(Clone, PartialEq)]
pub struct LogCode([u8; 16]);

impl LogCode {
    pub fn generate() -> Result<Self, String> {
        let mut b = [0; 16];
        getrandom::fill(&mut b).map_err(|e| e.to_string())?;
        Ok(LogCode(b))
    }

    pub fn parse(text: &str) -> Option<Self> {
        let hex: String = text.trim().chars().filter(|c| *c != '-').collect();
        if hex.len() != 32 || !hex.is_ascii() {
            return None;
        }
        let mut b = [0; 16];
        for (i, x) in b.iter_mut().enumerate() {
            *x = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
        }
        Some(LogCode(b))
    }

    /// Grouped for reading: `xxxxxxxx-xxxxxxxx-xxxxxxxx-xxxxxxxx`.
    pub fn text(&self) -> String {
        let group = |c: &[u8]| c.iter().map(|b| format!("{b:02x}")).collect::<String>();
        self.0.chunks(4).map(group).collect::<Vec<_>>().join("-")
    }

    pub fn load(path: &Path) -> Option<Self> {
        Self::parse(&std::fs::read_to_string(path).ok()?)
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, self.text())
    }

    fn derive(&self, purpose: &str) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(purpose.as_bytes());
        h.update(self.0);
        h.finalize().into()
    }

    fn topic(&self) -> String {
        self.derive("log relay topic v1")[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn cipher(&self) -> ChaCha20Poly1305 {
        ChaCha20Poly1305::new(&Key::from(self.derive("log relay key v1")))
    }
}

/// Encrypts `text` into messages of the form `id.part.parts.hex`.
fn seal(code: &LogCode, text: &str) -> Result<Vec<String>, String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let nonce: [u8; 12] = random[..12].try_into().unwrap();
    let packed = miniz_oxide::deflate::compress_to_vec(text.as_bytes(), 9);
    let mut blob = nonce.to_vec();
    blob.extend(
        code.cipher()
            .encrypt(&Nonce::from(nonce), &packed[..])
            .map_err(|_| "Encryption failed.")?,
    );
    let body = base64(&blob);
    let id: String = random[12..].iter().map(|b| format!("{b:02x}")).collect();
    let parts: Vec<_> = body
        .as_bytes()
        .chunks(CHUNK)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect();
    Ok(parts
        .iter()
        .enumerate()
        .map(|(i, p)| format!("{id}.{i}.{}.{p}", parts.len()))
        .collect())
}

/// Reassembles every complete log, oldest first. Anything else is ignored:
/// anybody could post junk if they guessed the topic.
fn open(code: &LogCode, messages: &[String]) -> Vec<String> {
    let mut order = Vec::new();
    let mut logs: BTreeMap<&str, BTreeMap<usize, (usize, &str)>> = BTreeMap::new();
    for m in messages {
        let mut f = m.splitn(4, '.');
        let (Some(id), Some(i), Some(n), Some(body)) = (f.next(), f.next(), f.next(), f.next()) else {
            continue;
        };
        let (Ok(i), Ok(n)) = (i.parse::<usize>(), n.parse::<usize>()) else {
            continue;
        };
        if i < n && n <= MAX_CHUNKS {
            if !logs.contains_key(id) {
                order.push(id);
            }
            logs.entry(id).or_default().insert(i, (n, body));
        }
    }
    order
        .into_iter()
        .filter_map(|id| {
            let parts = &logs[id];
            if parts.values().any(|(n, _)| *n != parts.len()) {
                return None;
            }
            let blob = unbase64(&parts.values().map(|p| p.1).collect::<String>())?;
            let (nonce, data) = blob.split_first_chunk::<12>()?;
            let packed = code.cipher().decrypt(&Nonce::from(*nonce), data).ok()?;
            let text = miniz_oxide::inflate::decompress_to_vec_with_limit(&packed, 4 * MAX_LOG).ok()?;
            String::from_utf8(text).ok()
        })
        .collect()
}

/// Parts on their way at the same time.
const LANES: usize = 3;
/// Tries for each part, and how long one may take. On a phone a part sometimes
/// gets stuck, while the next try goes through at once.
const TRIES: usize = 4;
const TRY_TIME: Duration = Duration::from_secs(8);

fn agent(url: &str, limit: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        // Also when the service sends it elsewhere. Only tests start without.
        .https_only(url.starts_with("https:"))
        .timeout_global(Some(limit))
        .user_agent("log-sender")
        .build()
        .into()
}

fn explain(e: &ureq::Error) -> String {
    match e {
        ureq::Error::StatusCode(429) => "Too many logs were sent. Wait a few minutes and try again.".into(),
        ureq::Error::StatusCode(c) => format!("The log service refused the log (error {c}). Copy or share it instead."),
        ureq::Error::Timeout(_) => {
            "The log service did not answer in time. Try again, or copy or share the log instead.".into()
        }
        _ => "Could not reach the log service. Check the internet connection, or copy or share the log instead.".into(),
    }
}

/// Sends these logs, each with the name of its device. `progress` hears how many
/// of all parts have arrived. Blocks; call it from a background thread.
pub fn send(code: &LogCode, logs: &[(&str, String)], progress: impl Fn(usize, usize) + Sync) -> Result<(), String> {
    let text: String = logs
        .iter()
        .map(|(source, log)| format!("==== {source} ====\n{}\n", recent(log)))
        .collect();
    deliver(
        &format!("{SERVER}/{}", code.topic()),
        &seal(code, &text)?,
        TRY_TIME,
        progress,
    )
}

fn deliver(url: &str, parts: &[String], limit: Duration, progress: impl Fn(usize, usize) + Sync) -> Result<(), String> {
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let lane = || -> Result<(), String> {
        let mut agent = agent(url, limit);
        while let Some(part) = parts.get(next.fetch_add(1, Ordering::Relaxed)) {
            let mut tries = 0;
            // Sending a part twice does no harm.
            while let Err(e) = agent
                .post(url)
                // Do not pass it on to a phone push service.
                .header("Firebase", "no")
                .send(part)
            {
                tries += 1;
                // The address is as secret as the code.
                crate::log!(
                    "sending a part failed, try {tries}: {}",
                    e.to_string().replace(url, "...")
                );
                let refused = matches!(e, ureq::Error::StatusCode(c) if c < 500);
                if refused || tries == TRIES {
                    // The other lanes can stop too.
                    next.store(parts.len(), Ordering::Relaxed);
                    return Err(explain(&e));
                }
                // The old connection may be the problem.
                agent = self::agent(url, limit);
                std::thread::sleep(Duration::from_millis(300 * tries as u64));
            }
            progress(done.fetch_add(1, Ordering::Relaxed) + 1, parts.len());
        }
        Ok(())
    };
    std::thread::scope(|s| {
        let lanes: Vec<_> = (0..LANES.min(parts.len())).map(|_| s.spawn(lane)).collect();
        lanes
            .into_iter()
            .try_for_each(|l| l.join().unwrap_or_else(|_| Err("Sending failed.".into())))
    })
}

/// Fetches and decrypts every log still held by the relay, oldest first.
pub fn fetch(code: &LogCode) -> Result<Vec<String>, String> {
    let url = format!("{SERVER}/{}/json?poll=1&since=all", code.topic());
    let body = agent(&url, Duration::from_secs(20))
        .get(url)
        .call()
        .and_then(|mut r| r.body_mut().read_to_string())
        .map_err(|e| e.to_string())?;
    let messages: Vec<String> = body
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|v| v.get("message")?.as_str().map(str::to_owned))
        .collect();
    Ok(open(code, &messages))
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// URL-safe base64 without padding.
pub(crate) fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 4 / 3 + 3);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

pub(crate) fn unbase64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    for c in text.as_bytes().chunks(4) {
        if c.len() == 1 {
            return None;
        }
        let mut n = 0u32;
        for i in 0..4 {
            let v = c.get(i).map_or(Some(0), |b| ALPHABET.iter().position(|a| a == b))?;
            n = n << 6 | v as u32;
        }
        out.extend_from_slice(&n.to_be_bytes()[1..c.len()]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_known_values() {
        for (raw, text) in [("f", "Zg"), ("fo", "Zm8"), ("foo", "Zm9v"), ("foob", "Zm9vYg")] {
            assert_eq!(base64(raw.as_bytes()), text);
            assert_eq!(unbase64(text).unwrap(), raw.as_bytes());
        }
        assert!(unbase64("a").is_none() && unbase64("a b=").is_none());
    }

    #[test]
    fn code_round_trips() {
        let c = LogCode::generate().unwrap();
        assert!(LogCode::parse(&format!(" {} \n", c.text())) == Some(c));
        assert!(LogCode::parse("1234").is_none() && LogCode::parse(&"é".repeat(16)).is_none());
    }

    #[test]
    fn logs_survive_reordering_and_junk_but_need_the_code() {
        let code = LogCode::generate().unwrap();
        // Poorly compressible, so it needs several messages.
        let mut noise = vec![0u8; 9000];
        getrandom::fill(&mut noise).unwrap();
        let long = base64(&noise);
        let mut m = seal(&code, &long).unwrap();
        assert!(m.len() > 2 && m.iter().all(|p| p.len() < 4096));
        assert!(!m.concat().contains(&long[..40]));
        m.reverse();
        m.insert(1, "junk".into());
        m.push("aa.0.1.AAAA".into());
        m.extend(seal(&code, "second").unwrap());
        assert_eq!(open(&code, &m), [long, "second".into()]);
        assert!(open(&LogCode::generate().unwrap(), &m).is_empty());
        m.remove(0);
        assert_eq!(open(&code, &m), ["second"]);
    }

    /// A relay that swallows the first request and fails the second.
    #[test]
    fn stuck_parts_are_sent_again() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/topic", l.local_addr().unwrap());
        let got = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = got.clone();
        std::thread::spawn(move || {
            for (turn, mut s) in l.incoming().flatten().enumerate() {
                let seen = seen.clone();
                std::thread::spawn(move || {
                    if turn == 0 {
                        return std::thread::sleep(Duration::from_secs(5));
                    }
                    let (mut buf, mut chunk) = (Vec::new(), [0; 4096]);
                    while let Ok(n @ 1..) = s.read(&mut chunk) {
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).into_owned();
                        let Some((_, body)) = text.split_once("\r\n\r\n") else {
                            continue;
                        };
                        if body.len() < 6 {
                            continue;
                        }
                        let status = if turn == 1 { "503 Busy" } else { "200 OK" };
                        if turn != 1 {
                            seen.lock().unwrap().push(body.to_owned());
                        }
                        let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        return;
                    }
                });
            }
        });
        let parts: Vec<_> = (0..7).map(|i| format!("part-{i}")).collect();
        let most = AtomicUsize::new(0);
        deliver(&url, &parts, Duration::from_millis(500), |n, all| {
            assert_eq!(all, 7);
            most.fetch_max(n, Ordering::Relaxed);
        })
        .unwrap();
        assert_eq!(most.into_inner(), 7);
        let got = got.lock().unwrap();
        assert!(parts.iter().all(|p| got.contains(p)), "{got:?}");
        // Nobody listens there.
        assert!(deliver("http://127.0.0.1:1/x", &parts, Duration::from_millis(200), |_, _| ()).is_err());
    }
}
