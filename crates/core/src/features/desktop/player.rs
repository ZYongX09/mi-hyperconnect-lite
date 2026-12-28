//! Linux-only, on-demand media worker. No network addresses or session data
//! appear on its command line. Its lifetime is owned by the CAST session.
use super::{Outcome, rtsp::Result, sink};
use std::{
    fs, net::Ipv4Addr, os::unix::fs::MetadataExt, path::PathBuf, process::Stdio, time::Duration,
};
use tokio::{
    io::{AsyncReadExt, BufReader},
    net::TcpStream,
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

fn path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let path = dir.join("mi-hyperconnect-player");
    let uid = fs::metadata("/proc/self").ok()?.uid();
    let file = fs::symlink_metadata(&path).ok()?;
    if !file.is_file()
        || file.mode() & 0o111 == 0
        || file.mode() & 0o6022 != 0
        || (file.uid() != uid && file.uid() != 0)
    {
        return None;
    }
    for ancestor in dir.ancestors() {
        let meta = fs::symlink_metadata(ancestor).ok()?;
        if !meta.is_dir() || meta.mode() & 0o022 != 0 || (meta.uid() != uid && meta.uid() != 0) {
            return None;
        }
    }
    Some(path)
}

pub(super) struct Player {
    stdin: ChildStdin,
    stdout: ChildStdout,
    displayed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Player {
    // Initializing SDL and paging in the codecs can outlast a phone's WFD
    // deadline. Only ask for the main screen once the helper is ready.
    pub(super) async fn prepare() -> Result<(Child, Self)> {
        let helper = path().ok_or(Outcome::PlayerMissing)?;
        let mut child = Command::new(helper)
            .arg("--prepare")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Outcome::PlayerFailed)?;
        let stdin = child.stdin.take().ok_or(Outcome::PlayerFailed)?;
        let mut stdout = child.stdout.take().ok_or(Outcome::PlayerFailed)?;
        let mut ready = [0; 6];
        if !matches!(
            timeout(Duration::from_secs(75), stdout.read_exact(&mut ready)).await,
            Ok(Ok(_))
        ) || &ready != b"READY\n"
        {
            return Err(Outcome::PlayerFailed);
        }
        Ok((
            child,
            Self {
                stdin,
                stdout,
                displayed: Default::default(),
            },
        ))
    }

    pub(super) fn displayed(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.displayed.clone()
    }

    pub(super) async fn show(mut self, mut tcp: TcpStream, peer: Ipv4Addr) -> Outcome {
        let (read, mut write) = tcp.split();
        let mut read = BufReader::new(read);
        let session = match timeout(
            Duration::from_secs(12),
            sink::setup(&mut read, &mut write, peer),
        )
        .await
        {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return e,
            Err(_) => return Outcome::MediaUnreachable,
        };
        let run = async {
            let mut first = [0; 12];
            let rendered = async {
                self.stdout
                    .read_exact(&mut first)
                    .await
                    .map_err(|_| Outcome::PlayerFailed)?;
                if &first != b"FIRST_FRAME\n" {
                    return Err(Outcome::PlayerFailed);
                }
                self.displayed
                    .store(true, std::sync::atomic::Ordering::Release);
                Ok(())
            };
            let pump = session.receive(&mut read, &mut write, &mut self.stdin);
            tokio::pin!(pump);
            tokio::select! {
                biased;
                result = timeout(Duration::from_secs(10), rendered) => result.map_err(|_| Outcome::PlayerFailed)??,
                result = &mut pump => { result?; return Err(Outcome::PlayerFailed); },
            }
            pump.await
        };
        let result: Result<sink::Stop> = run.await;
        match result {
            Ok(reason) => {
                if reason == sink::Stop::Trigger {
                    session.teardown(&mut write).await;
                }
                Outcome::Displayed
            }
            Err(e) => e,
        }
    }
}
