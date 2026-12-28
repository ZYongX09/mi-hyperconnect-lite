//! The source initiates Wi-Fi Display M1 even though the sink opens TCP.
use super::rtsp::{self, Item};
use anyhow::{Result, ensure};
use tokio::io::{AsyncRead, AsyncReadExt, BufReader};

pub(super) async fn source_options(input: impl AsyncRead + Unpin) -> Result<()> {
    let mut buf = BufReader::new(input.take(8192));
    ensure!(
        matches!(rtsp::read(&mut buf).await, Ok(Item::Control(msg)) if msg.is_options()),
        "not a WFD source greeting"
    );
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
        assert!(source_options(&[b'x'; 8192][..]).await.is_err());
    }
}
