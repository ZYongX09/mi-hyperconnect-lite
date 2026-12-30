//! The source initiates Wi-Fi Display M1 even though the sink opens TCP.
use super::{
    Outcome,
    rtsp::{self, Item, Result},
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, BufReader};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Greeting {
    Standard,
    Authentication(rtsp::Authentication),
    Extension,
}

// The passive path has no writer, even when the source pipelines another request.
pub(super) async fn source_options(input: impl AsyncRead + Unpin) -> Result<Greeting> {
    let mut buf = BufReader::new(input.take(8192));
    let Item::Control(msg) = rtsp::read(&mut buf).await? else {
        return Err(Outcome::NotWfd);
    };
    if !msg.is_options() {
        return Err(Outcome::NotWfd);
    }
    Ok(match msg.require_plain_profile() {
        Ok(()) => Greeting::Standard,
        Err(Outcome::MediaAuthentication(kind)) => Greeting::Authentication(kind),
        Err(_) => Greeting::Extension,
    })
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
        assert_eq!(read.unwrap(), Greeting::Standard);
        drop(sink);
        assert_eq!(source.read(&mut [0; 1]).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn first_request_reports_header_categories_without_returning_values() {
        use rtsp::Authentication::{MiPlay, Mixed, Rtsp};
        for (extra, expected) in [
            ("lib_version: example", Greeting::Standard),
            ("authMsg: test-only", Greeting::Authentication(MiPlay)),
            (
                "authAlgorithmTypes: example",
                Greeting::Authentication(MiPlay),
            ),
            (
                "X-Extra: test\r\nAuThKeYtYpE: example",
                Greeting::Authentication(MiPlay),
            ),
            ("WWW-Authenticate: test", Greeting::Authentication(Rtsp)),
            (
                "Proxy-Authenticate: test\r\nauthMsg: test",
                Greeting::Authentication(Mixed),
            ),
            (
                "authMsg: test\r\nauthKeyType: test\r\nWWW-Authenticate: test",
                Greeting::Authentication(Mixed),
            ),
            ("X-Extra: example", Greeting::Extension),
        ] {
            let wire = format!(
                "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\n{extra}\r\n\r\n"
            );
            assert_eq!(source_options(wire.as_bytes()).await, Ok(expected));
        }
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
