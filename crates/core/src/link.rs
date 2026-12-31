//! Pairing data (the QR code) and the encrypted connection.
//!
//! The QR code carries a fresh random key. Both ends prove they know it in a
//! Noise `NNpsk0` handshake, so nobody else on the Wi-Fi can join or listen,
//! and the key itself is never sent.
//!
//! When Wi-Fi drops, the phone connects again with the same key. Both ends say
//! how many messages they got, and whatever was lost is sent once more, so a
//! session continues where it was.

use crate::handover::{LogSink, take_log};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

const PATTERN: &str = "Noise_NNpsk0_25519_ChaChaPoly_SHA256";
const PROLOGUE: &[u8] = b"ColorMetr/1";
const MAX_FRAME: usize = 16 * 1024;
/// Data waiting to be read. The other side never sends this much at once.
const MAX_WAITING: usize = 1 << 20;
const TICK: Duration = Duration::from_millis(100);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a lost connection may take to come back.
const GRACE: Duration = Duration::from_secs(60);
/// The PC answers sooner than this, so the phone checks the connection then.
const PHONE_QUIET: Duration = Duration::from_millis(1500);
/// Longest silence between two such checks while the PC is just waiting too.
const PHONE_QUIET_MAX: Duration = Duration::from_secs(10);
/// How long one attempt to continue on a new connection may take.
const RETRY: Duration = Duration::from_secs(2);
/// Attempts may fail this long before the user hears about it.
const WORRY: Duration = Duration::from_secs(6);
/// While it waits, the phone sends an empty message this often. An idle iPhone
/// rests its Wi-Fi, and then messages reach it late.
const PING: Duration = Duration::from_millis(150);
/// A reading takes less than this, so the PC tells the user then.
const PC_QUIET: Duration = Duration::from_secs(15);
/// The PC says this often that it is still busy, well within [`PHONE_QUIET`].
const BEAT: Duration = Duration::from_millis(300);

pub type Cancel<'a> = &'a dyn Fn() -> bool;

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// What the QR code contains. Deliberately not `Debug`: it holds the key.
#[derive(Clone, PartialEq)]
pub struct Pairing {
    pub addrs: Vec<IpAddr>,
    pub port: u16,
    pub key: [u8; 32],
}

impl Pairing {
    pub fn generate(addrs: Vec<IpAddr>, port: u16) -> io::Result<Self> {
        let mut key = [0; 32];
        getrandom::fill(&mut key).map_err(other)?;
        Ok(Pairing { addrs, port, key })
    }

    pub fn to_uri(&self) -> String {
        let addrs: Vec<_> = self.addrs.iter().map(|a| a.to_string()).collect();
        let key: String = self.key.iter().map(|b| format!("{b:02x}")).collect();
        format!("colormetr://pair?v=1&a={}&p={}&k={key}", addrs.join(","), self.port)
    }

    /// Whether all addresses are in a home or office network. A link on a website
    /// could otherwise send the phone anywhere.
    pub fn nearby(&self) -> bool {
        self.addrs.iter().all(|a| match a {
            IpAddr::V4(a) => {
                let shared = a.octets()[0] == 100 && a.octets()[1] & 0xC0 == 64;
                a.is_private() || a.is_link_local() || a.is_loopback() || shared
            }
            IpAddr::V6(a) => a.is_unique_local() || a.is_unicast_link_local() || a.is_loopback(),
        })
    }

    pub fn parse(uri: &str) -> Option<Self> {
        let query = uri.trim().strip_prefix("colormetr://pair?")?;
        let get = |name: &str| {
            query
                .split('&')
                .find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == name))
                .map(|kv| kv.1)
        };
        if get("v")? != "1" {
            return None;
        }
        let addrs: Vec<IpAddr> = get("a")?.split(',').map(|a| a.parse().ok()).collect::<Option<_>>()?;
        let hex = get("k")?;
        if hex.len() != 64 || !hex.is_ascii() || addrs.is_empty() || addrs.len() > 8 {
            return None;
        }
        let mut key = [0; 32];
        for (i, b) in key.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
        }
        Some(Pairing {
            addrs,
            port: get("p")?.parse().ok()?,
            key,
        })
    }
}

/// First message on a connection that replaces a lost one.
#[derive(Serialize, Deserialize)]
struct Resume {
    /// Messages received from the other side so far.
    received: u64,
}

/// What it takes to get a lost connection back.
enum Side {
    Phone(Pairing),
    Pc(TcpListener, [u8; 32]),
}

pub struct Link {
    stream: TcpStream,
    noise: Option<snow::TransportState>,
    buf: Vec<u8>,
    side: Option<Side>,
    /// Both apps know how to continue a lost connection.
    resumable: bool,
    /// The connection failed and nothing can be sent or received.
    dead: bool,
    received: u64,
    sent: u64,
    /// The last messages, in case they did not arrive. The two sides take
    /// turns, so more than one or two are never on their way.
    recent: VecDeque<(u64, Vec<u8>)>,
    quiet: Duration,
    /// Longest wait for an answer while connecting.
    patience: Duration,
    /// The PC knows empty messages.
    pings: bool,
    /// Both apps can pass on the phone's log.
    logs: bool,
    lost: bool,
    on_lost: Option<Box<dyn FnMut(bool) + Send>>,
}

impl Link {
    fn new(stream: TcpStream) -> io::Result<Self> {
        stream.set_nonblocking(false)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(TICK))?;
        stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
        Ok(Link {
            stream,
            noise: None,
            buf: Vec::new(),
            side: None,
            resumable: false,
            dead: false,
            received: 0,
            sent: 0,
            recent: VecDeque::new(),
            quiet: PHONE_QUIET,
            patience: HANDSHAKE_TIMEOUT,
            pings: false,
            logs: false,
            lost: false,
            on_lost: None,
        })
    }

    fn retry(stream: TcpStream) -> io::Result<Self> {
        let mut link = Link::new(stream)?;
        link.patience = RETRY;
        Ok(link)
    }

    /// Called with `true` when the connection is lost and `false` when it is back.
    pub fn on_lost(&mut self, f: impl FnMut(bool) + Send + 'static) {
        self.on_lost = Some(Box::new(f));
    }

    /// Whether the other app can continue a lost connection too.
    pub fn set_resumable(&mut self, yes: bool) {
        self.resumable = yes && self.side.is_some();
    }

    /// Whether the PC knows the empty messages that keep the phone's Wi-Fi awake.
    pub fn set_pings(&mut self, yes: bool) {
        self.pings = yes && self.resumable && matches!(self.side, Some(Side::Phone(_)));
    }

    /// Whether the other app can pass on the phone's log.
    pub fn set_logs(&mut self, yes: bool) {
        self.logs = yes && self.resumable;
    }

    pub(crate) fn passes_logs(&self) -> bool {
        self.logs
    }

    /// From now on nobody needs to know about a lost connection.
    pub(crate) fn hush(&mut self) {
        self.on_lost = None;
    }

    fn tell(&mut self, lost: bool) {
        if self.lost != lost {
            self.lost = lost;
            crate::log!("{}", if lost { "connection lost" } else { "connection is back" });
            if let Some(f) = &mut self.on_lost {
                f(lost);
            }
        }
    }

    /// Phone side: tries every address in the QR code.
    pub fn connect(p: &Pairing, cancel: Cancel) -> io::Result<Self> {
        let mut last = other("No address to connect to");
        // iOS fails the first attempts while its local-network prompt is open.
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            for addr in &p.addrs {
                if cancel() {
                    return Err(ErrorKind::Interrupted.into());
                }
                let r = TcpStream::connect_timeout(&SocketAddr::new(*addr, p.port), Duration::from_secs(2))
                    .and_then(|s| Link::new(s)?.handshake(&p.key, true, cancel));
                match r {
                    Ok(mut link) => {
                        link.side = Some(Side::Phone(p.clone()));
                        return Ok(link);
                    }
                    Err(e) => {
                        crate::log!("connecting to {} failed: {e}", crate::log::mask(addr));
                        last = e;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        Err(last)
    }

    /// Desktop side: waits for the phone that scanned the code.
    pub fn accept(listener: &TcpListener, key: &[u8; 32], cancel: Cancel) -> io::Result<Self> {
        listener.set_nonblocking(true)?;
        while !cancel() {
            match listener.accept() {
                // A stranger without the key just gets dropped.
                Ok((s, from)) => match Link::new(s).and_then(|l| l.handshake(key, false, cancel)) {
                    Ok(mut link) => {
                        // On Windows a copy waits for connections again, which would freeze the session.
                        link.side = listener
                            .try_clone()
                            .and_then(|l| l.set_nonblocking(true).map(|()| l))
                            .ok()
                            .map(|l| Side::Pc(l, *key));
                        return Ok(link);
                    }
                    Err(e) => crate::log!("refused a connection from {}: {e}", crate::log::mask(&from.ip())),
                },
                Err(e) if e.kind() == ErrorKind::WouldBlock => std::thread::sleep(TICK),
                Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
                Err(e) => return Err(e),
            }
        }
        Err(ErrorKind::Interrupted.into())
    }

    fn handshake(mut self, key: &[u8; 32], initiator: bool, cancel: Cancel) -> io::Result<Self> {
        let b = snow::Builder::new(PATTERN.parse().map_err(other)?)
            .prologue(PROLOGUE)
            .and_then(|b| b.psk(0, key))
            .map_err(other)?;
        let mut hs = if initiator {
            b.build_initiator()
        } else {
            b.build_responder()
        }
        .map_err(other)?;
        let mut out = [0u8; 256];
        for writing in [initiator, !initiator] {
            if writing {
                let n = hs.write_message(&[], &mut out).map_err(other)?;
                self.write_frame(&out[..n])?;
            } else {
                let frame = self.read_frame(Some(self.patience), cancel)?;
                hs.read_message(&frame, &mut out).map_err(other)?;
            }
        }
        self.noise = Some(hs.into_transport_mode().map_err(other)?);
        Ok(self)
    }

    fn write_frame(&mut self, data: &[u8]) -> io::Result<()> {
        let mut frame = (data.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(data);
        self.stream.write_all(&frame)
    }

    /// A complete message that has already arrived.
    fn take_frame(&mut self) -> io::Result<Option<Vec<u8>>> {
        let Some(head) = self.buf.first_chunk::<4>() else {
            return Ok(None);
        };
        let len = u32::from_be_bytes(*head) as usize;
        if len > MAX_FRAME {
            return Err(ErrorKind::InvalidData.into());
        }
        if self.buf.len() < 4 + len {
            return Ok(None);
        }
        let rest = self.buf.split_off(4 + len);
        let frame = std::mem::replace(&mut self.buf, rest);
        Ok(Some(frame[4..].to_vec()))
    }

    /// Waits a moment for more data.
    fn poll(&mut self) -> io::Result<()> {
        if self.buf.len() > MAX_WAITING {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut chunk = [0; 4096];
        match self.stream.read(&mut chunk) {
            Ok(0) => Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                self.buf.extend_from_slice(&chunk[..n]);
                Ok(())
            }
            // A timeout without an error number is our own short wait.
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => Ok(()),
            Err(e) if e.kind() == ErrorKind::TimedOut && cfg!(windows) => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn read_frame(&mut self, timeout: Option<Duration>, cancel: Cancel) -> io::Result<Vec<u8>> {
        let start = Instant::now();
        loop {
            if let Some(f) = self.take_frame()? {
                return Ok(f);
            }
            if cancel() {
                return Err(ErrorKind::Interrupted.into());
            }
            if timeout.is_some_and(|t| start.elapsed() > t) {
                return Err(ErrorKind::TimedOut.into());
            }
            self.poll()?;
        }
    }

    /// Like [`Link::read_frame`], but gets a lost connection back.
    fn read_lasting(&mut self, timeout: Option<Duration>, cancel: Cancel) -> io::Result<Vec<u8>> {
        let start = Instant::now();
        let mut heard = Instant::now();
        let mut died: Option<Instant> = None;
        let mut quiet_for = self.quiet;
        let mut pinged = Instant::now();
        loop {
            if let Some(f) = self.take_frame()? {
                let plain = self.open(&f)?;
                if plain.is_empty() {
                    // Only says that the phone is still there.
                    heard = Instant::now();
                    continue;
                }
                self.tell(false);
                if start.elapsed() > PHONE_QUIET {
                    crate::log!(
                        "message {} came after {} ms",
                        self.received + 1,
                        start.elapsed().as_millis()
                    );
                }
                return Ok(plain);
            }
            if cancel() {
                return Err(ErrorKind::Interrupted.into());
            }
            if died.is_some_and(|d| d.elapsed() > GRACE) || timeout.is_some_and(|t| start.elapsed() > t + GRACE) {
                return Err(ErrorKind::TimedOut.into());
            }
            if self.dead {
                died.get_or_insert_with(Instant::now);
                std::thread::sleep(TICK);
            } else if let Err(e) = self.poll() {
                crate::log!("connection failed: {e}");
                self.dead = true;
                continue;
            }
            let phone = matches!(self.side, Some(Side::Phone(_)));
            let quiet = heard.elapsed() > if phone { quiet_for } else { PC_QUIET };
            // The PC may wait for the user without a time limit.
            if !phone && (self.dead || (quiet && timeout.is_some())) {
                self.tell(true);
            }
            if phone && !self.dead && !quiet {
                if self.pings && pinged.elapsed() > PING {
                    pinged = Instant::now();
                    self.dead = self.write_message(&[]).is_err();
                }
                continue;
            }
            match self.restore(cancel) {
                Ok(true) => {
                    crate::log!("connected again, {} ms into the wait", start.elapsed().as_millis());
                    (heard, died) = (Instant::now(), None);
                    quiet_for = (quiet_for * 2).min(PHONE_QUIET_MAX);
                    self.tell(false);
                }
                Ok(false) => {}
                Err(e) => {
                    if !phone || heard.elapsed() > quiet_for + WORRY {
                        self.tell(true);
                    }
                    crate::log!("reconnecting failed: {e}");
                }
            }
        }
    }

    /// Phone: connects again. PC: takes a new connection from the phone, if any.
    fn restore(&mut self, cancel: Cancel) -> io::Result<bool> {
        let mut fresh = match &self.side {
            Some(Side::Phone(p)) => {
                let mut found = Err(other("no address"));
                for addr in &p.addrs {
                    found = TcpStream::connect_timeout(&SocketAddr::new(*addr, p.port), Duration::from_secs(2))
                        .and_then(|s| Link::retry(s)?.handshake(&p.key, true, cancel));
                    if found.is_ok() || cancel() {
                        break;
                    }
                }
                found?
            }
            Some(Side::Pc(listener, key)) => match listener.accept() {
                Ok((s, _)) => Link::retry(s)?.handshake(key, false, cancel)?,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::ConnectionReset) => return Ok(false),
                Err(e) => return Err(e),
            },
            None => return Ok(false),
        };
        // The phone speaks first. An attempt it gave up on ends here.
        let mine = serde_json::to_vec(&Resume {
            received: self.received,
        })?;
        let phone = matches!(self.side, Some(Side::Phone(_)));
        if phone {
            fresh.write_message(&mine)?;
        }
        let frame = fresh.read_frame(Some(RETRY), cancel)?;
        let theirs: Resume = serde_json::from_slice(&fresh.open(&frame)?)?;
        if !phone {
            fresh.write_message(&mine)?;
        }
        (self.stream, self.noise, self.buf) = (fresh.stream, fresh.noise, fresh.buf);
        self.dead = false;
        for (n, plain) in self.recent.clone() {
            if n > theirs.received {
                crate::log!("sending message {n} again");
                self.write_message(&plain)?;
            }
        }
        Ok(true)
    }

    fn write_message(&mut self, plain: &[u8]) -> io::Result<()> {
        let mut out = vec![0; plain.len() + 16];
        let noise = self.noise.as_mut().ok_or(ErrorKind::NotConnected)?;
        let n = noise.write_message(plain, &mut out).map_err(other)?;
        self.write_frame(&out[..n])
    }

    fn open(&mut self, frame: &[u8]) -> io::Result<Vec<u8>> {
        let mut out = vec![0; frame.len()];
        let noise = self.noise.as_mut().ok_or(ErrorKind::NotConnected)?;
        let n = noise.read_message(frame, &mut out).map_err(other)?;
        out.truncate(n);
        Ok(out)
    }

    pub fn send<T: Serialize>(&mut self, msg: &T) -> io::Result<()> {
        let plain = serde_json::to_vec(msg)?;
        self.sent += 1;
        if self.recent.len() == 4 {
            self.recent.pop_front();
        }
        self.recent.push_back((self.sent, plain.clone()));
        if self.dead {
            // Goes out once the connection is back.
            return Ok(());
        }
        match self.write_message(&plain) {
            Err(_) if self.resumable => {
                self.dead = true;
                Ok(())
            }
            r => r,
        }
    }

    pub fn recv<T: DeserializeOwned>(&mut self, timeout: Option<Duration>, cancel: Cancel) -> io::Result<T> {
        let plain = if self.resumable {
            self.read_lasting(timeout, cancel)?
        } else {
            let frame = self.read_frame(timeout, cancel)?;
            self.open(&frame)?
        };
        self.received += 1;
        Ok(serde_json::from_slice(&plain)?)
    }

    /// PC side: does something slow while telling the phone that the PC is still
    /// there. Without that the phone takes the silence for a lost connection.
    pub fn during<T>(&mut self, work: impl FnOnce() -> T) -> T {
        // Every phone app that passes on its log knows empty messages.
        if !self.logs || !matches!(self.side, Some(Side::Pc(..))) {
            return work();
        }
        let (busy, done) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|s| {
            s.spawn(move || {
                while !self.dead && done.recv_timeout(BEAT) == Err(RecvTimeoutError::Timeout) {
                    self.dead = self.write_message(&[]).is_err();
                }
            });
            // Also dropped if the work panics, so the thread always ends.
            let _busy = busy;
            work()
        })
    }

    /// PC side, after the last message: stays around in the background until
    /// the phone has it and hangs up. Puts the phone's log into `sink`.
    pub fn finish(mut self, sink: Option<LogSink>) {
        self.on_lost = None;
        std::thread::spawn(move || {
            if let Some(sink) = sink {
                take_log(&mut self, sink);
            }
            let start = Instant::now();
            // Closing with something unread throws away the last message too.
            while !self.resumable && start.elapsed() < GRACE / 12 {
                if self.poll().is_err() {
                    return;
                }
            }
            if !self.resumable {
                return;
            }
            while start.elapsed() < GRACE / 2 {
                // The phone hangs up when it has the result, or comes back for it.
                if !self.dead && self.poll().is_err() {
                    self.dead = true;
                }
                if self.dead {
                    std::thread::sleep(TICK);
                }
                let _ = self.restore(&|| false);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_round_trips_and_rejects_junk() {
        let p = Pairing::generate(vec!["192.168.1.5".parse().unwrap(), "10.0.0.2".parse().unwrap()], 4242).unwrap();
        assert!(Pairing::parse(&p.to_uri()) == Some(p.clone()));
        for bad in [
            "",
            "https://example.com",
            "colormetr://pair?v=2&a=1.2.3.4&p=1&k=00",
            "colormetr://pair?v=1&a=x&p=1&k=00",
        ] {
            assert!(Pairing::parse(bad).is_none());
        }
    }

    #[test]
    fn links_only_lead_to_devices_nearby() {
        let near = |a: &[&str]| {
            let addrs = a.iter().map(|a| a.parse().unwrap()).collect();
            Pairing::generate(addrs, 1).unwrap().nearby()
        };
        assert!(near(&[
            "192.168.1.5",
            "10.0.0.2",
            "172.20.1.1",
            "100.80.0.1",
            "fe80::1"
        ]));
        for far in ["8.8.8.8", "172.32.0.1", "100.128.0.1", "2606:4700::1111"] {
            assert!(!near(&["192.168.1.5", far]), "{far}");
        }
    }

    #[test]
    fn wrong_key_is_refused_and_right_key_still_connects() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let good = Pairing::generate(vec!["127.0.0.1".parse().unwrap()], l.local_addr().unwrap().port()).unwrap();
        let key = good.key;
        let server = std::thread::spawn(move || {
            let mut link = Link::accept(&l, &key, &|| false).unwrap();
            link.recv::<String>(Some(Duration::from_secs(5)), &|| false).unwrap()
        });
        let s = TcpStream::connect(("127.0.0.1", good.port)).unwrap();
        assert!(Link::new(s).unwrap().handshake(&[7; 32], true, &|| false).is_err());
        Link::connect(&good, &|| false).unwrap().send(&"hello").unwrap();
        assert_eq!(server.join().unwrap(), "hello");
    }

    /// Passes data between the two, and can lose it like bad Wi-Fi does.
    struct Air {
        port: u16,
        /// 0 passes everything, 1 swallows it silently, 2 refuses.
        mode: std::sync::Arc<std::sync::atomic::AtomicU8>,
    }

    impl Air {
        fn new(to: u16) -> Self {
            use std::sync::atomic::Ordering::Relaxed;
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let mode = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0));
            let m = mode.clone();
            std::thread::spawn(move || {
                for a in l.incoming().flatten() {
                    if m.load(Relaxed) == 2 {
                        continue;
                    }
                    let b = TcpStream::connect(("127.0.0.1", to)).unwrap();
                    for (mut x, mut y) in [
                        (a.try_clone().unwrap(), b.try_clone().unwrap()),
                        (b.try_clone().unwrap(), a.try_clone().unwrap()),
                    ] {
                        let m = m.clone();
                        std::thread::spawn(move || {
                            x.set_read_timeout(Some(Duration::from_millis(10))).unwrap();
                            let mut swallowed = false;
                            let mut c = [0; 4096];
                            loop {
                                match x.read(&mut c) {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        // What was lost stays lost on this connection.
                                        swallowed |= m.load(Relaxed) == 1;
                                        if !swallowed && y.write_all(&c[..n]).is_err() {
                                            break;
                                        }
                                    }
                                    Err(e) if !matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => break,
                                    Err(_) => {}
                                }
                                if m.load(Relaxed) == 2 {
                                    break;
                                }
                            }
                            let _ = x.shutdown(std::net::Shutdown::Both);
                            let _ = y.shutdown(std::net::Shutdown::Both);
                        });
                    }
                }
            });
            Air { port, mode }
        }

        fn set(&self, mode: u8) {
            self.mode.store(mode, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The PC counts up and the phone answers each number.
    #[test]
    fn nothing_is_lost_or_repeated_when_the_connection_drops() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let air = Air::new(l.local_addr().unwrap().port());
        let p = Pairing::generate(vec!["127.0.0.1".parse().unwrap()], air.port).unwrap();
        let q = p.clone();
        let phone = std::thread::spawn(move || {
            let mut link = Link::connect(&q, &|| false).unwrap();
            link.set_resumable(true);
            link.quiet = Duration::from_millis(400);
            link.set_pings(true);
            let mut got = Vec::new();
            loop {
                let n: u32 = link.recv(Some(Duration::from_secs(20)), &|| false).unwrap();
                got.push(n);
                if n == 999 {
                    return got;
                }
                link.send(&(n * 2)).unwrap();
            }
        });
        let mut link = Link::accept(&l, &p.key, &|| false).unwrap();
        link.set_resumable(true);
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let e = events.clone();
        link.on_lost(move |lost| e.lock().unwrap().push(lost));
        for n in 0..60u32 {
            match n {
                10 | 30 => air.set(2),
                20 | 40 => air.set(1),
                _ => {}
            }
            let heal = air.mode.clone();
            if n % 10 == 0 {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(700));
                    heal.store(0, std::sync::atomic::Ordering::Relaxed);
                });
            }
            link.send(&n).unwrap();
            let back: u32 = link.recv(Some(Duration::from_secs(20)), &|| false).unwrap();
            assert_eq!(back, n * 2);
        }
        assert!(events.lock().unwrap().starts_with(&[true, false]));
        assert_eq!(events.lock().unwrap().last(), Some(&false));
        // The last message arrives even if the connection is gone just then.
        air.set(2);
        std::thread::sleep(Duration::from_millis(100));
        link.send(&999u32).unwrap();
        link.finish(None);
        air.set(0);
        let got = phone.join().unwrap();
        assert_eq!(got, (0..60).chain([999]).collect::<Vec<_>>());
    }

    #[test]
    fn an_older_app_still_fails_at_once() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let p = Pairing::generate(vec!["127.0.0.1".parse().unwrap()], l.local_addr().unwrap().port()).unwrap();
        let q = p.clone();
        let phone = std::thread::spawn(move || drop(Link::connect(&q, &|| false).unwrap()));
        let mut link = Link::accept(&l, &p.key, &|| false).unwrap();
        phone.join().unwrap();
        let start = Instant::now();
        assert!(link.recv::<u32>(Some(Duration::from_secs(20)), &|| false).is_err());
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn looking_for_a_returning_phone_never_waits() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let p = Pairing::generate(vec!["127.0.0.1".parse().unwrap()], port).unwrap();
        let q = p.clone();
        let phone = std::thread::spawn(move || Link::connect(&q, &|| false).unwrap());
        let mut link = Link::accept(&l, &p.key, &|| false).unwrap();
        let _phone = phone.join().unwrap();
        // Ends the wait if there is one, so the test fails instead of hanging.
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            drop(TcpStream::connect(("127.0.0.1", port)));
        });
        let start = Instant::now();
        assert!(!link.restore(&|| false).unwrap());
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    /// Lost messages cost a second or two each, not ten.
    #[test]
    fn a_swallowed_message_is_soon_replaced() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let air = Air::new(l.local_addr().unwrap().port());
        let p = Pairing::generate(vec!["127.0.0.1".parse().unwrap()], air.port).unwrap();
        let q = p.clone();
        let phone = std::thread::spawn(move || {
            let mut link = Link::connect(&q, &|| false).unwrap();
            link.set_resumable(true);
            link.set_pings(true);
            for n in 0..4u32 {
                assert_eq!(link.recv::<u32>(Some(Duration::from_secs(20)), &|| false).unwrap(), n);
                link.send(&n).unwrap();
            }
        });
        let mut link = Link::accept(&l, &p.key, &|| false).unwrap();
        link.set_resumable(true);
        for n in 0..4u32 {
            if n == 2 {
                // This connection stays silent from now on; new ones work.
                air.set(1);
            }
            let start = Instant::now();
            link.send(&n).unwrap();
            if n == 2 {
                std::thread::sleep(Duration::from_millis(100));
                air.set(0);
            }
            assert_eq!(link.recv::<u32>(Some(Duration::from_secs(20)), &|| false).unwrap(), n);
            assert!(start.elapsed() < Duration::from_millis(2500), "{:?}", start.elapsed());
        }
        phone.join().unwrap();
    }

    /// Waits on the PC, as for a new colour profile, must not look like a lost
    /// connection to the phone.
    #[test]
    fn a_busy_pc_keeps_the_connection() {
        for logs in [true, false] {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let p = Pairing::generate(vec!["127.0.0.1".parse().unwrap()], l.local_addr().unwrap().port()).unwrap();
            let q = p.clone();
            let phone = std::thread::spawn(move || {
                let mut link = Link::connect(&q, &|| false).unwrap();
                link.set_resumable(true);
                link.set_pings(true);
                for n in 0..2u32 {
                    assert_eq!(link.recv::<u32>(Some(Duration::from_secs(20)), &|| false).unwrap(), n);
                    link.send(&n).unwrap();
                }
            });
            let mut link = Link::accept(&l, &p.key, &|| false).unwrap();
            link.set_resumable(true);
            link.set_logs(logs);
            link.send(&0u32).unwrap();
            assert_eq!(link.recv::<u32>(Some(Duration::from_secs(20)), &|| false).unwrap(), 0);
            let before = link.stream.peer_addr().unwrap();
            link.during(|| std::thread::sleep(PHONE_QUIET * 2));
            link.send(&1u32).unwrap();
            assert_eq!(link.recv::<u32>(Some(Duration::from_secs(20)), &|| false).unwrap(), 1);
            // An older phone app hears nothing and comes back on a new connection.
            assert_eq!(link.stream.peer_addr().unwrap() == before, logs);
            phone.join().unwrap();
        }
    }
}
