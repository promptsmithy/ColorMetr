//! After a session the PC gets the phone's log, so that one file or one click
//! covers both. The result is already on both screens by then.

use crate::link::Link;
use crate::log;
use crate::relay::{base64, unbase64};
use crate::session::{ToDesktop, ToPhone};
use std::io::{self, ErrorKind};
use std::time::{Duration, Instant};

/// Most recent part of a log that is passed on or sent.
pub const MAX_LOG: usize = 120 * 1024;
/// Characters in one message. A message must stay below 16 KB.
const PART: usize = 12_000;
const MAX_PARTS: u32 = 40;
const LIMIT: Duration = Duration::from_secs(20);
/// The PC asks at once, unless the connection is lost or it is gone.
const FIRST: Duration = Duration::from_secs(8);

/// Where the PC puts the phone's log.
pub type LogSink = Box<dyn FnOnce(String) + Send>;

/// The end of `log`, at most [`MAX_LOG`] bytes.
pub fn recent(log: &str) -> &str {
    let mut from = log.len().saturating_sub(MAX_LOG);
    while !log.is_char_boundary(from) {
        from += 1;
    }
    &log[from..]
}

/// Phone side, after the session has ended in any way. Does nothing if the PC
/// does not ask for logs. Blocks for a moment.
pub fn give_log(link: &mut Link, text: &str) {
    if !link.passes_logs() {
        return;
    }
    link.hush();
    let body = base64(&miniz_oxide::deflate::compress_to_vec(recent(text).as_bytes(), 9));
    let parts: Vec<_> = body.as_bytes().chunks(PART).collect();
    let start = Instant::now();
    let mut give = || -> io::Result<()> {
        let mut limit = FIRST;
        loop {
            // Whatever else the PC still had to say is over.
            let ToPhone::Log { part } = link.recv(Some(limit), &|| start.elapsed() > limit)? else {
                continue;
            };
            limit = LIMIT;
            let Some(data) = parts.get(part as usize) else {
                return Ok(());
            };
            link.send(&ToDesktop::Log {
                part,
                parts: parts.len() as u32,
                data: String::from_utf8_lossy(data).into_owned(),
            })?;
        }
    };
    match give() {
        Ok(()) => log!("the PC has this log"),
        Err(e) => log!("the PC did not get this log: {e}"),
    }
}

/// PC side, after the last message of the session.
pub(crate) fn take_log(link: &mut Link, sink: LogSink) {
    if !link.passes_logs() {
        return;
    }
    let start = Instant::now();
    let mut take = || -> io::Result<String> {
        let bad = || io::Error::from(ErrorKind::InvalidData);
        let (mut body, mut next) = (String::new(), 0);
        loop {
            link.send(&ToPhone::Log { part: next })?;
            let (parts, data) = loop {
                match link.recv(Some(LIMIT), &|| start.elapsed() > LIMIT)? {
                    ToDesktop::Log { part, parts, data } if part == next => break (parts, data),
                    // For example a reading that was still on its way.
                    _ => {}
                }
            };
            if parts > MAX_PARTS {
                return Err(bad());
            }
            body += &data;
            next += 1;
            if next >= parts {
                break;
            }
        }
        // Tells the phone that it can hang up.
        link.send(&ToPhone::Log { part: next })?;
        let packed = unbase64(&body).ok_or_else(bad)?;
        let text = miniz_oxide::inflate::decompress_to_vec_with_limit(&packed, 2 * MAX_LOG).map_err(|_| bad())?;
        String::from_utf8(text).map_err(|_| bad())
    };
    match take() {
        Ok(text) => {
            log!("got the phone's log, {} KB", text.len() / 1024);
            sink(text);
        }
        Err(e) => log!("did not get the phone's log: {e}"),
    }
}
