//! The source initiates Wi-Fi Display M1 even though the sink opens TCP.
use anyhow::{Result, ensure};
use tokio::io::{AsyncRead, AsyncReadExt};

const MAX_HEADER: usize = 8192;

pub(super) async fn source_options(mut input: impl AsyncRead + Unpin) -> Result<()> {
    let mut buf = [0; MAX_HEADER];
    let mut filled = 0;
    loop {
        let n = input.read(&mut buf[filled..]).await?;
        ensure!(n != 0, "incomplete WFD greeting");
        let start = filled.saturating_sub(3);
        filled += n;
        if let Some(end) = buf[start..filled].windows(4).position(|w| w == b"\r\n\r\n") {
            return validate(&buf[..start + end]);
        }
        ensure!(filled < MAX_HEADER, "WFD greeting too long");
    }
}

fn validate(header: &[u8]) -> Result<()> {
    let mut lines = std::str::from_utf8(header)?.split("\r\n");
    ensure!(
        lines.next() == Some("OPTIONS * RTSP/1.0"),
        "not WFD OPTIONS"
    );
    let mut seq = false;
    let mut required = false;
    let mut length = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            anyhow::bail!("invalid header");
        };
        ensure!(
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
            "invalid header name"
        );
        ensure!(
            value
                .bytes()
                .all(|b| b.is_ascii_graphic() || matches!(b, b' ' | b'\t')),
            "invalid header value"
        );
        let value = value.trim();
        if name.eq_ignore_ascii_case("CSeq") {
            ensure!(
                !seq && value.bytes().all(|b| b.is_ascii_digit()) && value.parse::<u32>().is_ok(),
                "invalid CSeq"
            );
            seq = true;
        } else if name.eq_ignore_ascii_case("Require") {
            ensure!(
                !required && value.split(',').any(|v| v.trim() == "org.wfa.wfd1.0"),
                "unexpected WFD feature"
            );
            required = true;
        } else if name.eq_ignore_ascii_case("Content-Length") {
            ensure!(!length && value == "0", "unexpected WFD body");
            length = true;
        }
    }
    ensure!(seq && required, "incomplete WFD headers");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn m1_is_fragmentable_and_does_not_require_a_client_request() {
        let (source, mut sink) = tokio::io::duplex(2);
        let mut source = source;
        let greeting = b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\n\r\n";
        let (write, read) = tokio::join!(source.write_all(greeting), source_options(&mut sink));
        write.unwrap();
        read.unwrap();
        drop(sink);
        assert_eq!(source.read(&mut [0; 1]).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn unrelated_protocols_ambiguous_headers_and_truncation_are_not_m1() {
        for bad in [
            "RTSP/1.0 200 OK\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\n\r\n",
            "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n\r\n",
            "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nCSeq: 2\r\nRequire: org.wfa.wfd1.0\r\n\r\n",
            "OPTIONS * RTSP/1.0\r\nCSeq: -2\r\nRequire: org.wfa.wfd1.0\r\n\r\n",
            "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\nContent-Length: 2\r\n\r\n",
            "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\n",
        ] {
            assert!(source_options(bad.as_bytes()).await.is_err());
        }
        assert!(source_options(&[b'x'; MAX_HEADER][..]).await.is_err());
    }
}
