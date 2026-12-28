//! One authenticated request, one reply. The check never subscribes to the UI
//! event stream, which also carries account details and clipboard previews.
use super::*;
use mi_core::features::desktop::{Availability, Outcome};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Check {
    /// Read the current authenticated phone's capabilities without contacting it.
    Status,
    /// Ask the phone to create the main screen, validate WFD OPTIONS, then close.
    Probe,
}

pub(super) async fn serve(
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    commands: &tmpsc::Sender<DaemonCommand>,
) {
    let Ok(Ok(Some(line))) =
        tokio::time::timeout(IPC_AUTH_TIMEOUT, read_line_limited(reader, 64)).await
    else {
        return;
    };
    let Ok(check) = serde_json::from_str::<Check>(&line) else {
        return;
    };
    let (reply, mut result) = tmpsc::channel(1);
    if commands
        .try_send(DaemonCommand::DesktopCheck { check, reply })
        .is_err()
    {
        let _ = write_line_timeout(writer, br#""Busy""#).await;
        return;
    }
    let mut extra = [0u8];
    let response = tokio::select! {
        biased;
        _ = reader.read(&mut extra) => return,
        value = result.recv() => value,
        _ = tokio::time::sleep(Duration::from_secs(45)) => None,
    };
    if let Some(value) = response
        && let Ok(bytes) = serde_json::to_vec(&value)
    {
        let _ = write_line_timeout(writer, &bytes).await;
    }
}

fn request(ep: &IpcEndpoint, action: Check) -> Result<Outcome> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, ep.port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
    stream.set_read_timeout(Some(IPC_AUTH_TIMEOUT))?;
    stream.set_write_timeout(Some(IPC_AUTH_TIMEOUT))?;
    let mut reader = authenticate_client(&mut stream, &ep.token, false, false, false, &[], true)?;
    if action == Check::Probe {
        stream.set_read_timeout(Some(Duration::from_secs(48)))?;
    }
    writeln!(stream, "{}", serde_json::to_string(&action)?)?;
    stream.flush()?;
    let line = read_line_sync_limited(&mut reader, 256)?.context("后台未返回妙享桌面检查结果")?;
    serde_json::from_str(&line).context("后台不支持此版本的妙享桌面检查")
}

pub(crate) fn run(action: Check) -> Result<()> {
    let ep = load_endpoint().context("请先启动同一版本的互联后台")?;
    let exe = std::env::current_exe()?;
    anyhow::ensure!(
        ep.exe_path
            .as_deref()
            .is_some_and(|p| paths_refer_to_same_exe(p, &exe)),
        "当前后台不是这一版程序，未发起任何请求"
    );
    if action == Check::Probe {
        println!(
            "仅向唯一已认证手机申请一次主屏，请在手机上确认。检测到 MiPlay 首包或超时后自动关闭，不显示或保存画面。"
        );
    }
    let result = request(&ep, action)?;
    match result {
        Outcome::Capability(Availability::Ready) if action == Check::Status => {
            println!("手机已声明妙享桌面能力并开启开关；未申请投屏，未验证手机授权。")
        }
        Outcome::WfdOptions { media_parameters } if action == Check::Probe => {
            println!(
                "已收到主屏配置和 MiPlay WFD OPTIONS；含附加媒体参数：{}。未开始播放。",
                if media_parameters { "是" } else { "否" }
            );
        }
        other => anyhow::bail!(
            "{}",
            match other {
                Outcome::NoPhone => "没有已认证的在线手机。请先在互联客户端连接手机。",
                Outcome::MultiplePhones => "有多台在线手机，未自动选择目标。",
                Outcome::Busy => "已有检查任务或 CAST 通道忙，请稍后再试。",
                Outcome::Capability(Availability::Unavailable) =>
                    "未能核实当前局域网手机的身份或 CAST 服务。",
                Outcome::Capability(Availability::SwitchOff) =>
                    "请在手机上开启设备互联和妙享桌面。",
                Outcome::Capability(Availability::Unsupported) =>
                    "手机没有声明完整的通用电脑支持条件。",
                Outcome::ChannelFailed => "未建立专用 CAST 通道，可能正被其他会话使用。",
                Outcome::ChannelClosed => "连接、账号或设备状态已改变，已停止检查。",
                Outcome::NoResponse => "未在时限内收到有效主屏配置。",
                Outcome::WaitingPermission => "手机端授权尚未完成。",
                Outcome::PermissionDenied => "手机未授予录屏权限，已停止检查。",
                Outcome::Locked => "手机处于锁定状态，已停止检查。",
                Outcome::Private => "手机正在保护敏感窗口，已停止检查。",
                Outcome::Hidden => "手机已隐藏主屏，已停止检查。",
                Outcome::InvalidResponse => "主屏控制消息不完整或版本不兼容。",
                Outcome::MediaUnreachable => "无法确认原局域网路由，或 MiPlay 连接超时。",
                Outcome::NotWfd => "收到主屏配置，但未识别到匹配的 WFD 首包。",
                Outcome::CleanupUnconfirmed => "未能确认 CAST 通道关闭，请检查手机上的投屏状态。",
                _ => "后台返回了不匹配的检查结果。",
            }
        ),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dedicated_check_is_authenticated_private_and_single_use() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let ep = IpcEndpoint {
            port: listener.local_addr().unwrap().port(),
            token: uuid::Uuid::new_v4().to_string(),
            version: None,
            exe_path: None,
            pid: None,
        };
        let (tx, mut rx) = tmpsc::channel(2);
        let (broadcast, _) = broadcast::channel(4);
        let (stop, stopping) = watch::channel(false);
        let snapshot = Arc::new(Mutex::new(DaemonSnapshot::default()));
        snapshot
            .lock()
            .unwrap()
            .pending_send_files
            .push(PathBuf::from("queued"));
        let srv = tokio::spawn(run_server_on_listener(
            listener,
            ep.token.clone(),
            tx,
            broadcast.clone(),
            snapshot.clone(),
            stopping,
            || panic!(),
            |_| panic!(),
        ));
        let mut wrong = ep.clone();
        wrong.token = uuid::Uuid::new_v4().to_string();
        assert!(
            tokio::task::spawn_blocking(move || request(&wrong, Check::Probe))
                .await
                .unwrap()
                .is_err()
        );
        assert!(rx.try_recv().is_err());
        for mode in [Check::Status, Check::Probe] {
            let client = ep.clone();
            let result = tokio::task::spawn_blocking(move || request(&client, mode));
            let Some(DaemonCommand::DesktopCheck { check, reply }) =
                tokio::time::timeout(Duration::from_secs(3), rx.recv())
                    .await
                    .unwrap()
            else {
                panic!("missing authenticated check")
            };
            assert_eq!(check, mode);
            assert_eq!(broadcast.receiver_count(), 0);
            reply.send(Outcome::NoPhone).await.unwrap();
            assert_eq!(result.await.unwrap().unwrap(), Outcome::NoPhone);
        }
        assert_eq!(snapshot.lock().unwrap().pending_send_files.len(), 1);
        stop.send(true).unwrap();
        srv.await.unwrap().unwrap();
    }
}
