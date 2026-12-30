//! Bounded RTSP/1.0 messages and RTP-over-RTSP interleaving on one TCP stream.
use super::Outcome;
use std::collections::BTreeMap;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub(super) type Result<T> = std::result::Result<T, Outcome>;
const MAX_HEADER: usize = 8192;
const MAX_BODY: usize = 16 * 1024;
pub(super) const TCP: &str = "RTP/AVP/TCP;interleaved=0-1";

pub(super) enum Item {
    Control(Message),
    Packet(u8, Vec<u8>),
}

pub(super) struct Message {
    pub start: String,
    pub seq: u32,
    headers: BTreeMap<String, String>,
    pub body: String,
}

fn number(text: &str) -> Result<u32> {
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Outcome::NotWfd);
    }
    text.parse().map_err(|_| Outcome::NotWfd)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Authentication {
    MiPlay,
    Rtsp,
    Mixed,
}

fn authentication_header(name: &str) -> Option<Authentication> {
    match name {
        "authmsg" | "authmsgack" | "authalgorithmtypes" | "authalgorithmval" | "authkeytype" => {
            Some(Authentication::MiPlay)
        }
        "www-authenticate"
        | "authorization"
        | "proxy-authenticate"
        | "proxy-authorization"
        | "authentication-info"
        | "proxy-authentication-info" => Some(Authentication::Rtsp),
        _ => None,
    }
}

impl Message {
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers.get(key).map(String::as_str)
    }

    pub fn is_options(&self) -> bool {
        self.start == "OPTIONS * RTSP/1.0"
            && self.body.is_empty()
            && self
                .header("require")
                .is_some_and(|v| v.split(',').any(|t| t.trim() == "org.wfa.wfd1.0"))
    }

    pub fn session(&self) -> Result<&str> {
        let value = self.header("session").ok_or(Outcome::NotWfd)?;
        let mut parts = value.split(';');
        let id = parts.next().unwrap_or_default().trim();
        if let Some(param) = parts.next() {
            let seconds = param
                .trim()
                .strip_prefix("timeout=")
                .ok_or(Outcome::NotWfd)?;
            if number(seconds)? == 0 || parts.next().is_some() {
                return Err(Outcome::NotWfd);
            }
        }
        if id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(Outcome::NotWfd);
        }
        Ok(id)
    }

    pub fn check_transport(&self) -> Result<()> {
        // A source may terminate the interleaved channel pair with one semicolon.
        let transport = self
            .header("transport")
            .ok_or(Outcome::UnsupportedTransport)?;
        if transport.strip_suffix(';').unwrap_or(transport) != TCP {
            return Err(Outcome::UnsupportedTransport);
        }
        Ok(())
    }

    pub fn expect_ok(&self, seq: u32) -> Result<()> {
        if self.seq != seq || !self.start.starts_with("RTSP/1.0 200 ") || !self.body.is_empty() {
            return Err(Outcome::NotWfd);
        }
        Ok(())
    }

    pub fn require_plain_profile(&self) -> Result<()> {
        // Do not answer unimplemented protection or vendor challenges as if they
        // were optional. An unsupported exchange stops before advertising formats.
        let authentication = self
            .headers
            .keys()
            .filter_map(|key| authentication_header(key))
            .reduce(|a, b| if a == b { a } else { Authentication::Mixed });
        if let Some(kind) = authentication {
            return Err(Outcome::MediaAuthentication(kind));
        }
        if self.start.starts_with("RTSP/1.0 401 ") || self.start.starts_with("RTSP/1.0 407 ") {
            return Err(Outcome::MediaAuthentication(Authentication::Rtsp));
        }
        for (key, value) in &self.headers {
            match key.as_str() {
                "cseq" | "date" | "user-agent" | "server" | "lib_version" | "lib-version"
                | "content-length" | "content-type" | "public" | "timeout" | "range"
                | "rtp-info" => {}
                "session" => {
                    self.session()?;
                }
                "transport" if self.start.starts_with("RTSP/1.0 ") => self.check_transport()?,
                "require" if value == "org.wfa.wfd1.0" => {}
                _ => return Err(Outcome::UnsupportedProfile),
            }
        }
        Ok(())
    }
}

pub(super) async fn read(input: &mut (impl AsyncBufRead + Unpin)) -> Result<Item> {
    let first = input
        .fill_buf()
        .await
        .map_err(|_| Outcome::MediaUnreachable)?
        .first()
        .copied();
    match first {
        None => return Err(Outcome::MediaUnreachable),
        Some(b'$') => {
            let mut head = [0; 4];
            input
                .read_exact(&mut head)
                .await
                .map_err(|_| Outcome::NotWfd)?;
            let size = usize::from(u16::from_be_bytes([head[2], head[3]]));
            if head[1] > 1 || size < 4 {
                return Err(Outcome::NotWfd);
            }
            let mut body = vec![0; size];
            input
                .read_exact(&mut body)
                .await
                .map_err(|_| Outcome::NotWfd)?;
            return Ok(Item::Packet(head[1], body));
        }
        _ => {}
    }
    let mut remaining = MAX_HEADER;
    let mut start = None;
    let mut headers = BTreeMap::new();
    loop {
        let mut line = Vec::new();
        let n = (&mut *input)
            .take(remaining as u64)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| Outcome::NotWfd)?;
        let line = line.strip_suffix(b"\r\n").ok_or(Outcome::NotWfd)?;
        remaining -= n;
        if line.is_empty() {
            break;
        }
        if !line
            .iter()
            .all(|&b| b.is_ascii_graphic() || matches!(b, b' ' | b'\t'))
        {
            return Err(Outcome::NotWfd);
        }
        let text = std::str::from_utf8(line).map_err(|_| Outcome::NotWfd)?;
        if start.is_none() {
            start = Some(text.to_owned());
            continue;
        }
        let (key, value) = text.split_once(':').ok_or(Outcome::NotWfd)?;
        let key = key.to_ascii_lowercase();
        // Keep only values consumed by the protocol. In particular, no authentication
        // or unknown extension value should survive in the parsed message.
        let value = match key.as_str() {
            "cseq" | "content-type" | "content-length" | "public" | "require" | "session"
            | "transport" => value.trim(),
            _ => "",
        };
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            || headers.len() >= 64
            || headers.insert(key, value.to_owned()).is_some()
        {
            return Err(Outcome::NotWfd);
        }
    }
    let start = start.ok_or(Outcome::NotWfd)?;
    let seq = number(headers.get("cseq").ok_or(Outcome::NotWfd)?)?;
    let len = headers
        .get("content-length")
        .map(|v| number(v))
        .transpose()?
        .unwrap_or(0) as usize;
    if len > MAX_BODY
        || (len > 0
            && !headers
                .get("content-type")
                .is_some_and(|v| v.eq_ignore_ascii_case("text/parameters")))
    {
        return Err(Outcome::NotWfd);
    }
    let mut bytes = vec![0; len];
    input
        .read_exact(&mut bytes)
        .await
        .map_err(|_| Outcome::NotWfd)?;
    if !bytes
        .iter()
        .all(|b| b.is_ascii_graphic() || matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
    {
        return Err(Outcome::NotWfd);
    }
    let body = String::from_utf8(bytes).map_err(|_| Outcome::NotWfd)?;
    Ok(Item::Control(Message {
        start,
        seq,
        headers,
        body,
    }))
}

pub(super) async fn control(input: &mut (impl AsyncBufRead + Unpin)) -> Result<Message> {
    let Item::Control(msg) = read(input).await? else {
        return Err(Outcome::NotWfd);
    };
    msg.require_plain_profile()?;
    Ok(msg)
}

pub(super) async fn send(
    output: &mut (impl AsyncWrite + Unpin),
    start: &str,
    seq: u32,
    fields: &str,
    body: &str,
) -> Result<()> {
    let mut text = format!("{start}\r\nCSeq: {seq}\r\n{fields}");
    if !body.is_empty() {
        text.push_str(&format!(
            "Content-Type: text/parameters\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    text.push_str("\r\n");
    text.push_str(body);
    output
        .write_all(text.as_bytes())
        .await
        .map_err(|_| Outcome::MediaUnreachable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn authentication_values_are_not_retained_or_accepted_as_plain() {
        let wire = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\nauthMsg: test-only\r\n\r\n";
        let Item::Control(m) = read(&mut &wire[..]).await.unwrap() else {
            panic!()
        };
        assert_eq!(m.header("authmsg"), Some(""));
        assert_eq!(
            m.require_plain_profile(),
            Err(Outcome::MediaAuthentication(Authentication::MiPlay))
        );
        let duplicate = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nauthMsg: test\r\nAUTHMSG: test\r\n\r\n";
        assert!(matches!(
            read(&mut &duplicate[..]).await,
            Err(Outcome::NotWfd)
        ));
    }

    #[tokio::test]
    async fn separates_text_and_interleaved_data_without_overreading() {
        let mut data = Vec::new();
        send(
            &mut data,
            "RTSP/1.0 200 OK",
            3,
            "Session: x;timeout=45\r\n",
            "abcd",
        )
        .await
        .unwrap();
        data.extend_from_slice(b"$\x01\x00\x04data");
        let mut input = &data[..];
        let m = control(&mut input).await.unwrap();
        assert_eq!(
            (m.seq, m.session().unwrap(), m.body.as_str()),
            (3, "x", "abcd")
        );
        assert!(matches!(read(&mut input).await, Ok(Item::Packet(1,v)) if v==b"data"));
        assert!(input.is_empty());
    }

    #[tokio::test]
    async fn rejects_ambiguous_truncated_and_nonmatching_messages() {
        for mut data in [
            b"$\x00\x01\x00abcd".as_slice(),
            b"$\x02\x00\x04abcd",
            b"RTSP/1.0 200 OK\r\nCSeq: 9\r\ncseq: 9\r\n\r\n",
            b"RTSP/1.0 200 OK\r\nCSeq: 9\r\nContent-Length: 65535\r\n\r\n",
        ] {
            assert!(read(&mut data).await.is_err());
        }
        let reply = b"RTSP/1.0 200 OK\r\nCSeq: 3\r\n\r\n";
        let m = control(&mut &reply[..]).await.unwrap();
        assert!(m.expect_ok(4).is_err());
        assert!(m.session().is_err());
        for session in [
            "",
            "one;timeout=",
            "x;timeout=0",
            "x;timeout=3;other=1",
            "x y",
            "one;two",
        ] {
            let reply = format!("RTSP/1.0 200 OK\r\nCSeq: 3\r\nSession: {session}\r\n\r\n");
            assert!(control(&mut reply.as_bytes()).await.is_err());
        }
        let vendor = b"RTSP/1.0 200 OK\r\nCSeq: 3\r\nX-Vendor-Challenge: unknown\r\n\r\n";
        let Item::Control(message) = read(&mut &vendor[..]).await.unwrap() else {
            panic!()
        };
        assert_eq!(message.header("x-vendor-challenge"), Some(""));
        assert!(matches!(
            control(&mut &vendor[..]).await,
            Err(Outcome::UnsupportedProfile)
        ));
    }
}
