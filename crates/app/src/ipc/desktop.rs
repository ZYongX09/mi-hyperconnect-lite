//! One authenticated request, one reply. The check never subscribes to the UI
//! event stream, which also carries account details and clipboard previews.
use super::*;
use mi_core::{
    features::desktop::{
        Authentication, Availability, ControlTrace, DeviceSync, Greeting, Outcome, Reception,
        RelayStatus, Report, Retirement, ScreenClose, SyncDetails, SyncFrame, SyncMedium,
        SyncModules, SyncRejection,
    },
    protocol::messages::{
        mirror::desktop::{ControlKind, MediaParameters},
        upgrade::DirectRejection,
    },
};

fn parameter_label(parameters: MediaParameters) -> &'static str {
    match parameters {
        MediaParameters::Absent => "未提供",
        MediaParameters::Empty => "已提供但为空",
        MediaParameters::NonEmpty => "非空",
    }
}

fn authentication_label(kind: Authentication) -> &'static str {
    match kind {
        Authentication::MiPlay => "检测到 MiPlay 媒体认证扩展，当前版本未实现该认证",
        Authentication::Rtsp => "检测到 RTSP 认证要求，当前版本没有可用的认证方式",
        Authentication::Mixed => "同时检测到 MiPlay 和 RTSP 认证头，未选择或降级认证方式",
    }
}

fn reception_label(stage: Reception) -> &'static str {
    match stage {
        Reception::Listening => "已监听，未取得通过准入的请求",
        Reception::LanAccepted => "手机已请求局域网 CAST",
        Reception::DirectAccepted => "手机已请求 Wi-Fi Direct",
        Reception::DirectJoining => "已取得建组通知，开始准备直连",
        Reception::DirectAttached => "Direct 链路已认证，未确认 SDK 就绪",
        Reception::LanReady => "局域网 CAST 已就绪",
        Reception::DirectReady => "Direct 链路已认证，CAST 已就绪",
    }
}

fn sync_label(sync: DeviceSync) -> &'static str {
    match sync {
        DeviceSync::NotSeen => "未收到符合条件的同步请求",
        DeviceSync::Requested => "收到请求，未完成认证",
        DeviceSync::Authenticated => "已认证，未通过服务准入",
        DeviceSync::Accepted => "服务已准入，尚未交换设备信息",
        DeviceSync::Sent => "已发送设备信息，未收到确认",
        DeviceSync::Replied => "已核对手机信息并排队回复",
        DeviceSync::Confirmed => "已收到匹配手机的同步确认",
        DeviceSync::Rejected => "同步被拒绝或未通过校验",
    }
}

fn sync_rejection(reason: SyncRejection) -> &'static str {
    match reason {
        SyncRejection::Binding => "同步连接与当前已认证的 CAST 会话不匹配",
        SyncRejection::Service => "同步服务名与初始请求不一致",
        SyncRejection::MissingTrust => "同步请求未提供配对信任等级",
        SyncRejection::TrustMismatch => "同步请求的信任等级与已认证连接不匹配",
        SyncRejection::Medium => "同步请求的连接类型不受支持",
        SyncRejection::EmptyUpgrade => "同步请求附带了空的链路升级字段",
        SyncRejection::Upgrade => "同步请求附带了额外的链路升级数据",
        SyncRejection::PeerAck => "手机未接受同步服务应答",
        SyncRejection::InvalidDeviceMessage => "设备同步消息格式异常或缺少设备信息",
        SyncRejection::PeerStatus => "手机返回设备同步失败状态",
        SyncRejection::DeviceIdentity => "同步设备与已认证手机不匹配",
        SyncRejection::DeviceCapability => "未能复核手机的账号或妙享能力",
        SyncRejection::Framing => "手机声明的同步帧格式无效或发生变化",
    }
}

fn sync_description(stage: DeviceSync, details: SyncDetails) -> String {
    let mut text = details
        .rejection
        .map(sync_rejection)
        .unwrap_or_else(|| sync_label(stage))
        .to_owned();
    if details.attempts > 1 {
        text.push_str(&format!("；第 {} 次同步", details.attempts));
    }
    if let Some(medium) = details.medium {
        let label = match medium {
            SyncMedium::Omitted => "未指定",
            SyncMedium::Direct => "P2P",
            SyncMedium::Wlan => "WLAN",
            SyncMedium::Other => "其他",
        };
        text.push_str(&format!("；请求类型：{label}"));
    }
    if let Some(frame) = details.frame {
        let label = match frame {
            SyncFrame::Networking => "Networking（4）已验证",
            SyncFrame::Sdk => "SDK（5）已验证",
            SyncFrame::WrongLink => "物理链路不匹配",
            SyncFrame::NotReady => "服务未就绪或会话已失效",
            SyncFrame::Plaintext => "未加密，已丢弃",
            SyncFrame::BadNetworkFrame => "Networking（4）验证失败",
            SyncFrame::BadSdkFrame => "SDK（5）验证失败",
            SyncFrame::OtherModule => "非设备同步模块，已忽略",
            SyncFrame::UnknownMessage => "未识别的同步消息",
            SyncFrame::SendFailed => "同步消息未能排队发送",
        };
        text.push_str(&format!("；最近数据帧：{label}"));
    }
    if let Some(modules) = details.modules {
        let label = match modules {
            SyncModules::MessageCenter => "消息中心（1）",
            SyncModules::Other => "其他模块",
            SyncModules::Both => "消息中心（1）、其他模块",
        };
        text.push_str(&format!("；另见：{label}，已忽略"));
    }
    text
}

fn control_label(kind: ControlKind) -> &'static str {
    use ControlKind::*;
    match kind {
        Handshake => "握手",
        MainScreen => "主屏创建",
        OtherScreen => "其他屏幕创建",
        Prepare => "主屏准备",
        Size => "尺寸变化",
        Receipt => "主屏配置回执",
        SubscreenUpdate => "副屏更新",
        ScreenUpdate => "主屏配置更新",
        UnknownConfig => "其他主屏配置",
        Permission => "权限状态",
        Protection => "屏幕保护",
        ProtectionOff => "保护解除通知",
        Disconnect => "手机断开",
        NetworkState => "手机网络状态",
        P2pState => "P2P 状态",
        Status => "其他状态变化",
        PhoneInfo => "手机信息",
        Simple => "其他简单事件",
        PhoneTimeout => "手机超时通知",
        WifiStatus => "Wi-Fi 连接状态",
        HandoffPrepare => "接力连接准备",
        ScreenButton => "屏幕控制按钮事件",
        ScreenCommand => "屏幕命令",
        Relay => "接力业务",
        FunctionStatus => "功能可用性",
        Broadcast => "广播通知",
        AppLocked => "应用已锁定",
        RelayState => "接力状态更新",
        SyncReply => "应用数据同步响应",
        HandoffReply => "接力连接准备响应",
        RunApp => "启动手机应用",
        GetAppData => "获取应用数据请求",
        RunCloud => "电脑端云服务启动请求",
        FilesTitle => "文件管理标题更新",
        NotesTitle => "笔记标题更新",
        RecentFiles => "最近文件更新",
        Wallpaper => "壁纸更新",
        RunFailed => "手机应用启动失败",
        RunAppV2 => "启动手机应用（新版）",
        QueryHotspot => "热点信息查询",
        MccTips => "MCC 提示",
        NoEvent => "简单事件未指定类别",
        BadEvent => "简单事件格式异常",
        DragCapability => "功能可用性（应用拖放）",
        MirrorFeatures => "功能可用性（其他镜像能力）",
        BadFeatures => "功能可用性（格式未识别）",
        Other => "未分类消息",
    }
}

fn control_description(trace: ControlTrace) -> Option<String> {
    let first = trace.first?;
    let mut text = format!("首个 CAST 控制消息：{}", control_label(first));
    let others = trace
        .kinds()
        .filter(|&kind| kind != first)
        .map(control_label)
        .collect::<Vec<_>>();
    if !others.is_empty() {
        text.push_str("；另见：");
        text.push_str(&others.join("、"));
    }
    if let Some(relay) = trace.relay {
        let label = match relay {
            RelayStatus::App => "应用接力，未启用接力应答",
            RelayStatus::Zero => "非应用准备（类型 0），有会话，未应答",
            RelayStatus::ZeroNoId => "非应用准备（类型 0），无有效会话，不应答",
            RelayStatus::Two => "非应用准备（类型 2），有会话，不应答",
            RelayStatus::TwoNoId => "非应用准备（类型 2），无有效会话，不应答",
            RelayStatus::MainWait => "类型 0，设备核对前检查已结束，未申请主屏",
            RelayStatus::MainBlocked => "类型 0，未满足本次主屏申请条件",
            RelayStatus::MainQueued => "类型 0，电脑主屏申请已排队，未发送应用接力应答",
            RelayStatus::MainFailed => "类型 0，电脑主屏申请未能排队",
            RelayStatus::OtherType => "非应用接力，不应答",
            RelayStatus::MissingType => "未提供接力类型，不应答",
            RelayStatus::NoSession => "缺少有效接力会话，不应答",
            RelayStatus::Invalid => "准备字段有冲突或格式不支持，不应答",
            RelayStatus::WaitSync => "应用接力，应答前检查已结束，未发送请求",
            RelayStatus::Blocked => "本次接力不符合应答条件，未应答",
            RelayStatus::AckQueued => "应用接力应答已排队，未申请镜像",
            RelayStatus::OpenQueued => "应用接力应答和镜像请求均已排队，未确认手机接受",
            RelayStatus::SendFailed => "接力应答未能排队，未申请镜像",
        };
        text.push_str(&format!("；接力：{label}"));
    }
    Some(text)
}

fn cleanup_message(report: Report) -> Option<String> {
    if !report.cleanup_unconfirmed() {
        return None;
    }
    let mut issues = Vec::new();
    match report.close {
        ScreenClose::NotRequired | ScreenClose::Sent => {}
        ScreenClose::ChannelClosed => issues.push("发送关闭请求前通道已断开"),
        ScreenClose::Failed => issues.push("主屏关闭请求发送失败"),
        ScreenClose::TimedOut => issues.push("主屏关闭请求发送超时"),
    }
    match report.retirement {
        Retirement::NotRequired | Retirement::Confirmed => {}
        Retirement::SessionEnded => issues.push("会话已结束，无法确认注销监听"),
        Retirement::QueueClosed => issues.push("监听命令队列已关闭"),
        Retirement::QueueTimeout => issues.push("注销监听排队超时"),
        Retirement::AckLost => issues.push("未取得注销监听回执"),
        Retirement::AckTimeout => issues.push("等待注销监听回执超时"),
        Retirement::ReleaseFailed => issues.push("CAST 通道释放失败"),
        Retirement::ReleaseTimeout => issues.push("CAST 通道释放超时"),
    }
    if report.restore_unconfirmed {
        issues.push("未确认原 Wi-Fi 已恢复，请检查 NetworkManager");
    }
    if report.close != ScreenClose::NotRequired {
        issues.push("请核对手机上的投屏状态");
    }
    Some(format!("清理提示：{}。", issues.join("；")))
}

fn direct_rejection(reason: DirectRejection) -> &'static str {
    match reason {
        DirectRejection::RequestMedium => "手机的 CAST 请求与附带链路信息不匹配。未切网。",
        DirectRejection::QueryFrame => "手机的 Direct 查询缺失、格式错误或包含冲突消息。未切网。",
        DirectRejection::QueryMedium => "手机业务请求与 Direct 查询指定的网络类型不一致。未切网。",
        DirectRejection::ServerCapability => {
            "手机的 Direct 查询没有明确声明可建组，或能力标志异常。未切网。"
        }
        DirectRejection::MissingRoles => "手机的 Direct 查询没有附带角色候选。未切网。",
        DirectRejection::RoleMedium => "手机角色候选指定的链路类型不兼容。未切网。",
        DirectRejection::NoCommonRole => "手机没有提供普通 GC/GO 角色组合。未切网。",
        DirectRejection::AmbiguousRoles => "手机提供了重复或异常的 Direct 角色候选。未切网。",
        DirectRejection::CandidateNotServer => {
            "手机提供了普通 GC/GO 组合，但没有声明可作为该组的 GO。未切网。"
        }
        DirectRejection::OfferFrame => "已匹配角色候选，但没有收到有效的手机建组通知。未切网。",
        DirectRejection::OfferMedium => "已收到建组通知，但网络类型不是单一 Wi-Fi Direct。未切网。",
        DirectRejection::SelectedRole => {
            "已收到建组通知，但手机选定的角色与电脑仅作 GC 的声明不匹配。未切网。"
        }
        DirectRejection::WifiConfig => "已收到建组通知，但没有 Wi-Fi Direct 组配置。未切网。",
        DirectRejection::WifiAware => {
            "建组通知包含 Wi-Fi Aware 配置，不能当作普通 Wi-Fi Direct。未切网。"
        }
        DirectRejection::MissingEndpoint => "建组通知没有提供 KCP 服务端点。未切网。",
        DirectRejection::EndpointAddress => "建组通知的 KCP 地址不是可用的私网 IPv4。未切网。",
        DirectRejection::EndpointPort => "建组通知的 KCP 端口缺失或超出范围。未切网。",
        DirectRejection::GroupName => "建组通知未提供有效的 DIRECT- 临时网络名称。未切网。",
        DirectRejection::GroupSecurity => "建组通知的临时网络安全配置不符合 WPA2 要求。未切网。",
        DirectRejection::ServerAddress => "建组通知附带的服务端无线地址格式无效。未切网。",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Check {
    /// Read the current authenticated phone's capabilities without contacting it.
    Status,
    /// Ask the phone to create the main screen, validate WFD OPTIONS, then close.
    Probe,
    /// Inspect WFD through the first query, or only read OPTIONS for opaque media parameters.
    Inspect,
    /// View only an explicitly supported WFD/TCP stream. Requires the native player.
    View,
    /// Inspect one phone-initiated CAST or validate its Direct roles, without switching Wi-Fi.
    Listen,
    /// Receive one new phone-initiated main screen on the current LAN.
    Receive,
    /// Ask the initiating phone for one group offer; do not scan, join, or request media.
    InspectGroup,
    /// Allow one phone-initiated Wi-Fi Direct handoff for inspection; may disconnect Wi-Fi.
    ListenDirect,
    /// Allow one phone-initiated Wi-Fi Direct handoff and display; may disconnect Wi-Fi.
    ReceiveDirect,
    /// Reply to one verified Direct app handoff and request its mirror; no playback.
    RelayDirect,
    /// Request one main screen on a new phone-initiated Direct channel; no app ACK or playback.
    MainDirect,
}

impl Check {
    pub(crate) fn allows_direct(self) -> bool {
        matches!(
            self,
            Self::ListenDirect | Self::ReceiveDirect | Self::RelayDirect | Self::MainDirect
        )
    }

    pub(crate) fn reserves_transfer(self) -> bool {
        self == Self::InspectGroup || self.allows_direct()
    }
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
    let budget = match check {
        Check::View | Check::Receive | Check::ReceiveDirect => 1920,
        Check::InspectGroup => 90,
        Check::ListenDirect | Check::RelayDirect | Check::MainDirect => 180,
        Check::Listen => 140,
        Check::Inspect => 65,
        Check::Status | Check::Probe => 55,
    };
    let response = tokio::select! {
        biased;
        _ = reader.read(&mut extra) => return,
        value = result.recv() => value,
        _ = tokio::time::sleep(Duration::from_secs(budget)) => None,
    };
    if let Some(value) = response
        && let Ok(bytes) = serde_json::to_vec(&value)
    {
        let _ = write_line_timeout(writer, &bytes).await;
    }
}

const MAX_REPORT_BYTES: usize = 512;

fn request(ep: &IpcEndpoint, action: Check) -> Result<Report> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, ep.port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
    stream.set_read_timeout(Some(IPC_AUTH_TIMEOUT))?;
    stream.set_write_timeout(Some(IPC_AUTH_TIMEOUT))?;
    let mut reader = authenticate_client(&mut stream, &ep.token, false, false, false, &[], true)?;
    let seconds = match action {
        Check::Status => 3,
        Check::Probe => 60,
        Check::Inspect => 70,
        Check::View | Check::Receive | Check::ReceiveDirect => 1930,
        Check::InspectGroup => 100,
        Check::ListenDirect | Check::RelayDirect | Check::MainDirect => 190,
        Check::Listen => 150,
    };
    stream.set_read_timeout(Some(Duration::from_secs(seconds)))?;
    writeln!(stream, "{}", serde_json::to_string(&action)?)?;
    stream.flush()?;
    let line = read_line_sync_limited(&mut reader, MAX_REPORT_BYTES)?
        .context("后台未返回妙享桌面检查结果")?;
    serde_json::from_str::<Report>(&line)
        .or_else(|_| serde_json::from_str::<Outcome>(&line).map(Report::from))
        .context("后台不支持此版本的妙享桌面检查")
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
    if action == Check::Inspect {
        println!(
            "仅向唯一已认证手机申请一次主屏，请在手机上确认。附加参数非空时只读 WFD 首包，否则最多检查到能力查询。不协商播放或保存画面。"
        );
    }
    if action == Check::View {
        println!(
            "将申请一次手机主屏，请在手机上确认。仅支持原生 TCP 交织视频；按 Esc 或关闭窗口结束，不录制或回传键鼠。"
        );
    }
    if matches!(action, Check::Listen | Check::Receive) {
        println!(
            "请在手机上发起一次妙享桌面。只等待新请求，不主动开屏、不切换 Wi-Fi。{}",
            if action == Check::Listen {
                "仅检查，不播放。"
            } else {
                "收到主屏后尝试显示，按 Esc 退出。"
            }
        );
    }
    if action == Check::InspectGroup {
        println!(
            "请在手机上发起一次妙享桌面。手机可能临时建组；电脑仅检查建组通知，不扫描、不切换 Wi-Fi、不请求画面。"
        );
    }
    if action.allows_direct() {
        println!(
            "本次允许手机发起 Wi-Fi Direct，可能暂时断网。{}请在手机上发起一次妙享桌面。结束后请等原 Wi-Fi 恢复，不要强行停止后台。",
            match action {
                Check::RelayDirect =>
                    "仅在核对同一手机发起的应用接力后，应答一次并申请镜像。请在手机上确认授权；只检查，不播放。",
                Check::MainDirect =>
                    "仅在带会话的类型 0 准备和同一手机同步通过后，由电脑申请一次主屏，不发应用接力应答。请在手机上确认授权；只检查，不播放。",
                Check::ListenDirect => "只检查，不播放。",
                _ => "等播放器准备窗口出现后再操作，按 Esc 退出。",
            }
        );
    }
    let report = request(&ep, action)?;
    if let Some(reception) = report.reception {
        println!("接收进度：{}。", reception_label(reception));
        if matches!(
            reception,
            Reception::DirectAttached | Reception::DirectReady
        ) || report.sync != DeviceSync::NotSeen
        {
            println!(
                "直连设备同步：{}。",
                sync_description(report.sync, report.sync_details)
            );
        }
    }
    if let Some(text) = control_description(report.controls) {
        println!("{text}。");
    }
    let result = print_outcome(action, report.outcome);
    if let Some(cleanup) = cleanup_message(report) {
        if let Err(error) = result {
            anyhow::bail!("{error}\n{cleanup}");
        }
        anyhow::bail!("{cleanup}");
    }
    result
}

fn print_outcome(action: Check, result: Outcome) -> Result<()> {
    match result {
        Outcome::DirectRequired if action == Check::Listen => {
            println!(
                "手机请求了 Wi-Fi Direct，普通 GC/GO 角色匹配。当前命令不允许切网；可用 inspect-group 检查一次建组通知。"
            );
        }
        Outcome::Capability(Availability::Ready) if action == Check::Status => {
            println!("手机已声明妙享桌面能力并开启开关；未申请投屏，未验证手机授权。")
        }
        Outcome::GroupChecked {
            server_id_present,
            group_address_present,
            static_hint,
        } if action == Check::InspectGroup => {
            let present = |v| if v { "有" } else { "无" };
            println!(
                "手机建组通知校验通过。组标识：{}；无线地址：{}；可用静态地址提示：{}。电脑未扫描、未切网、未连接媒体。",
                present(server_id_present),
                present(group_address_present),
                present(static_hint)
            );
        }
        Outcome::WfdOptions {
            media_parameters,
            greeting,
        } if action == Check::Probe
            || (media_parameters == MediaParameters::NonEmpty
                && matches!(
                    action,
                    Check::Inspect
                        | Check::Listen
                        | Check::ListenDirect
                        | Check::RelayDirect
                        | Check::MainDirect
                )) =>
        {
            let category = match greeting {
                Greeting::Standard => "未见已知认证头，不代表可以明文播放",
                Greeting::Authentication(kind) => authentication_label(kind),
                Greeting::Extension => "检测到未支持的扩展头",
            };
            println!(
                "已收到 MiPlay WFD OPTIONS；附加媒体参数：{}。{}。只读首包，未回复、未请求播放。",
                parameter_label(media_parameters),
                category
            );
        }
        Outcome::GreetingFailed {
            media_parameters,
            timed_out,
        } => {
            let reason = if timed_out {
                "等待 WFD 首包超时"
            } else {
                "未收到完整有效的 WFD 首包"
            };
            anyhow::bail!(
                "主屏已创建，附加媒体参数：{}。媒体 TCP 已连接，{}。未回复、未请求播放。",
                parameter_label(media_parameters),
                reason
            );
        }
        Outcome::WfdQuery {
            media_parameters,
            offer,
        } if matches!(
            action,
            Check::Inspect
                | Check::Listen
                | Check::ListenDirect
                | Check::RelayDirect
                | Check::MainDirect
        ) =>
        {
            println!(
                "主屏创建时附加媒体参数：{}。",
                parameter_label(media_parameters)
            );
            let yes = |present| if present { "是" } else { "否" };
            println!(
                "已收到 WFD 能力查询，未回答或播放。查询不等于最终选用。\n基础 TCP 视频三项齐全：{}；多路 TCP：{}；MPT：{}；内容保护：{}；安全窗口：{}；镜像控制：{}；其他未知能力：{}。",
                yes(offer.tcp_video),
                yes(offer.multi),
                yes(offer.mpt),
                yes(offer.protection),
                yes(offer.secure_window),
                yes(offer.control),
                yes(offer.other)
            );
        }
        Outcome::Displayed
            if matches!(action, Check::View | Check::Receive | Check::ReceiveDirect) =>
        {
            println!("妙享桌面会话已结束，播放器已确认显示画面。")
        }
        other => anyhow::bail!(
            "{}",
            match other {
                Outcome::NoPhone => "没有已认证的在线手机。请先在互联客户端连接手机。",
                Outcome::MultiplePhones => "有多台在线手机，未自动选择目标。",
                Outcome::Busy => "已有检查、文件传输或通道正在使用，请稍后再试。",
                Outcome::Capability(Availability::Unavailable) =>
                    "未能核实当前局域网手机的身份或 CAST 服务。",
                Outcome::Capability(Availability::RestoringLan) =>
                    "已回到局域网会话，但尚未收到手机的新数据。请等通信恢复或重新认证后再试；本次未开始监听或申请主屏。",
                Outcome::Capability(Availability::SwitchOff) =>
                    "请在手机上开启设备互联和妙享桌面。",
                Outcome::Capability(Availability::Unsupported) =>
                    "手机没有声明完整的通用电脑支持条件。",
                Outcome::ChannelFailed => "未建立专用 CAST 通道，可能正被其他会话使用。",
                Outcome::ChannelClosed => "连接、账号或设备状态已改变，已停止检查。",
                Outcome::NoIncoming =>
                    "60 秒内没有收到新的手机妙享桌面请求。请先等待，再在手机上发起。",
                Outcome::AssociationFailed => "手机已请求 CAST，但 SDK 关联没有完成，未开始播放。",
                Outcome::GroupNotRequested =>
                    "手机本次只请求了局域网连接，没有 Direct 建组通知。未切网、未接收画面。",
                Outcome::DirectRequired =>
                    "手机请求了 Wi-Fi Direct，普通 GC/GO 角色匹配。当前命令不允许切网，已结束。若可暂时断网，请改用 listen-direct 后在手机上重新发起。",
                Outcome::DirectUnavailable =>
                    "未确认有可用的无线网卡，或手机是当前热点网关。未切网。",
                Outcome::DirectOfferMissing =>
                    "已回复仅作为 Wi-Fi Direct 客户端，未收到手机建组通知。未切网。",
                Outcome::DirectRejected(reason) => direct_rejection(reason),
                Outcome::DirectPrepareFailed =>
                    "已收到手机建组通知，但未找到可用的临时网络，或扫描期间连接已改变。未切网。",
                Outcome::DirectActivationFailed =>
                    "未能确认 NetworkManager 已激活本次临时连接，可能已被取消或替换。未开始播放。",
                Outcome::DirectAssociationFailed =>
                    "手机临时网络的无线关联未完成或连接已中断，未确认取得地址。未开始播放。",
                Outcome::DirectWifiAuthFailed =>
                    "手机临时网络的无线认证阶段未完成。iwd 连接超时也可能产生此提示，不能据此判断密码错误。未开始播放。",
                Outcome::DirectDhcpFailed =>
                    "已进入临时网络的 IPv4 配置阶段，DHCP 未完成或地址分配失败。未开始播放。",
                Outcome::DirectAddressFailed =>
                    "临时网络已激活，但无线网卡没有取得可用的同网段地址，或路由校验失败。未开始播放。",
                Outcome::DirectAttachFailed =>
                    "已取得临时网络地址，但 Direct 通道认证或路由复核未完成。未开始播放。",
                Outcome::DirectFailed => "手机取消或未完成 Direct 链路协商。未回退到局域网播放。",
                Outcome::RestoreUnconfirmed =>
                    "未确认原 Wi-Fi 已恢复。请检查 NetworkManager 的当前连接和手机投屏状态。",
                Outcome::OtherScreen => "收到应用、任务或副屏请求，不当作手机主屏处理。",
                Outcome::PrepareOnly => "仅收到准备通知，未收到手机主屏创建消息。",
                Outcome::NoResponse => "CAST 已就绪，25 秒内未收到完整的主屏控制帧。",
                Outcome::HandshakeOnly => "只收到 CAST 握手，25 秒内未收到主屏创建通知。",
                Outcome::ControlOnly => "已收到 CAST 控制消息，25 秒内未收到有效主屏创建通知。",
                Outcome::RelayEnded => "接力请求超时、重复或设备同步已改变，已停止本次检查。",
                Outcome::RelayNeedsDirect => "本次没有建立专属 Direct 通道，未应答接力或请求镜像。",
                Outcome::RelayFailed => "接力发送未完成，已停止检查，不会自动重试。",
                Outcome::AppLocked => "手机已锁定应用，已停止检查。",
                Outcome::WaitingPermission =>
                    "手机发送了等待授权通知，本次会话已停止。请核对手机端是否已允许。",
                Outcome::PermissionDenied => "手机未授予录屏权限，已停止检查。",
                Outcome::Locked => "手机处于锁定状态，已停止检查。",
                Outcome::Private => "手机正在保护敏感窗口，已停止检查。",
                Outcome::Hidden => "手机已隐藏主屏，已停止检查。",
                Outcome::InvalidResponse => "主屏控制消息不完整或版本不兼容。",
                Outcome::MediaUnreachable => "无法确认当前手机的媒体路由，或 MiPlay 连接超时。",
                Outcome::NotWfd => "主屏已创建，但 WFD 消息不完整或与当前会话不匹配。",
                Outcome::NonEmptyParameters =>
                    "主屏创建成功，但附加媒体参数非空，当前播放器不支持该初始化流程。未连接媒体端口，未请求播放。",
                Outcome::MediaAuthentication(kind) => authentication_label(kind),
                Outcome::ParametersChanged(MediaParameters::Empty) =>
                    "主屏配置更新携带空的附加媒体参数，已停止，未重新协商。",
                Outcome::ParametersChanged(_) =>
                    "主屏配置更新携带非空附加媒体参数，已停止，未重新协商。",
                Outcome::UnsupportedQuery =>
                    "手机查询了尚未支持的 WFD 能力，未发送格式声明或播放请求。",
                Outcome::UnsupportedSelection => "手机选择的媒体参数与已声明能力不符，未开始播放。",
                Outcome::UnsupportedTransport => "手机未确认单连接 TCP 交织传输，未开始播放。",
                Outcome::UnsupportedProfile =>
                    "当前会话需要尚未支持的媒体保护、格式或传输方式，已停止，未切换到其他投屏方案。",
                Outcome::PlayerMissing =>
                    "缺少可信的同目录 mi-hyperconnect-player，请按 docs/shared-desktop.md 安装。",
                Outcome::PlayerFailed => "原生播放器未确认出图或已异常结束。",
                Outcome::CleanupUnconfirmed =>
                    "未能确认主屏关闭请求或 CAST 通道清理，请检查手机上的投屏状态。",
                _ => "后台返回了不匹配的检查结果。",
            }
        ),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_rejections_do_not_share_the_wfd_transport_error_or_return_peer_data() {
        use DirectRejection::*;
        let reasons = [
            RequestMedium,
            QueryFrame,
            QueryMedium,
            ServerCapability,
            MissingRoles,
            RoleMedium,
            NoCommonRole,
            AmbiguousRoles,
            CandidateNotServer,
            OfferFrame,
            OfferMedium,
            SelectedRole,
            WifiConfig,
            WifiAware,
            MissingEndpoint,
            EndpointAddress,
            EndpointPort,
            GroupName,
            GroupSecurity,
            ServerAddress,
        ];
        let mut labels = std::collections::BTreeSet::new();
        for reason in reasons {
            let label = direct_rejection(reason);
            assert!(label.contains("未切网") && labels.insert(label));
            let status = Outcome::DirectRejected(reason);
            let bytes = serde_json::to_vec(&status).unwrap();
            assert!(bytes.len() < 64);
            assert_eq!(serde_json::from_slice::<Outcome>(&bytes).unwrap(), status);
        }
    }

    #[test]
    fn control_summary_deduplicates_the_first_kind_and_hides_unrecognized_values() {
        assert!(control_description(ControlTrace::default()).is_none());
        let trace: ControlTrace = serde_json::from_value(serde_json::json!({
            "first": "PhoneInfo",
            "seen": (1u32 << ControlKind::PhoneInfo as u8) | (1u32 << ControlKind::HandoffPrepare as u8) | (1u32 << 31)
        })).unwrap();
        let text = control_description(trace).unwrap();
        assert_eq!(text, "首个 CAST 控制消息：手机信息；另见：接力连接准备");
        assert!(
            serde_json::from_value::<ControlTrace>(serde_json::json!({"first":"bogus","seen":0}))
                .is_err()
        );
    }

    #[test]
    fn control_labels_only_include_recognized_capabilities_and_event_categories() {
        let trace: ControlTrace = serde_json::from_value(serde_json::json!({
            "first": "HandoffPrepare", "relay":"Two",
            "seen": (1u64 << ControlKind::HandoffPrepare as u8)
                | (1u64 << ControlKind::QueryHotspot as u8)
                | (1u64 << ControlKind::DragCapability as u8) | (1u64 << 63)
        }))
        .unwrap();
        let text = control_description(trace).unwrap();
        assert_eq!(
            text,
            "首个 CAST 控制消息：接力连接准备；另见：热点信息查询、功能可用性（应用拖放）；接力：非应用准备（类型 2），有会话，不应答"
        );
    }

    #[test]
    fn direct_sync_distinguishes_request_shape_from_peer_and_device_rejection() {
        use SyncRejection::*;
        let mut labels = std::collections::BTreeSet::new();
        for reason in [
            Binding,
            Service,
            MissingTrust,
            TrustMismatch,
            Medium,
            EmptyUpgrade,
            Upgrade,
            PeerAck,
            InvalidDeviceMessage,
            PeerStatus,
            DeviceIdentity,
            DeviceCapability,
            Framing,
        ] {
            let details = SyncDetails {
                attempts: 6,
                medium: Some(SyncMedium::Wlan),
                rejection: Some(reason),
                ..Default::default()
            };
            let label = sync_description(DeviceSync::Rejected, details);
            assert!(label.contains("第 6 次同步") && label.contains("WLAN"));
            assert!(labels.insert(label));
        }
        assert_eq!(
            sync_description(DeviceSync::Confirmed, SyncDetails::default()),
            sync_label(DeviceSync::Confirmed)
        );
    }

    #[test]
    fn sync_diagnostics_distinguish_both_headers_and_failures_without_data() {
        use SyncFrame::*;
        let mut labels = std::collections::BTreeSet::new();
        for frame in [
            Networking,
            Sdk,
            WrongLink,
            NotReady,
            Plaintext,
            BadNetworkFrame,
            BadSdkFrame,
            OtherModule,
            UnknownMessage,
            SendFailed,
        ] {
            let details = SyncDetails {
                frame: Some(frame),
                ..Default::default()
            };
            let label = sync_description(DeviceSync::Accepted, details);
            assert!(label.contains("最近数据帧") && labels.insert(label));
        }
    }

    #[test]
    fn wifi_join_failures_do_not_blame_dhcp_before_address_configuration() {
        let mut labels = std::collections::BTreeSet::new();
        for (failure, stage) in [
            (Outcome::DirectActivationFailed, "NetworkManager"),
            (Outcome::DirectAssociationFailed, "无线关联"),
            (Outcome::DirectWifiAuthFailed, "不能据此判断密码错误"),
            (Outcome::DirectDhcpFailed, "DHCP"),
            (Outcome::DirectAddressFailed, "同网段"),
        ] {
            let text = print_outcome(Check::ListenDirect, failure)
                .unwrap_err()
                .to_string();
            assert!(text.contains(stage));
            assert_eq!(text.contains("DHCP"), failure == Outcome::DirectDhcpFailed);
            assert!(labels.insert(text));
        }
    }

    #[test]
    fn ignored_modules_are_reported_separately_from_the_device_frame() {
        for (modules, expected) in [
            (SyncModules::MessageCenter, "消息中心（1）"),
            (SyncModules::Other, "其他模块"),
            (SyncModules::Both, "消息中心（1）、其他模块"),
        ] {
            let text = sync_description(
                DeviceSync::Replied,
                SyncDetails {
                    frame: Some(SyncFrame::Sdk),
                    modules: Some(modules),
                    ..Default::default()
                },
            );
            assert!(text.contains("SDK（5）已验证"));
            assert!(text.contains(expected) && text.contains("排队回复"));
            assert!(!text.contains("剪贴板"));
        }
    }

    #[test]
    fn cleanup_does_not_claim_a_screen_was_opened_by_an_idle_listener() {
        let mut report = Report::from(Outcome::ChannelClosed);
        report.reception = Some(Reception::Listening);
        report.retirement = Retirement::SessionEnded;
        let message = cleanup_message(report).unwrap();
        assert!(message.contains("注销监听"));
        assert!(!message.contains("主屏") && !message.contains("投屏"));
        assert_eq!(report.outcome, Outcome::ChannelClosed);
        report.retirement = Retirement::Confirmed;
        assert!(cleanup_message(report).is_none());
    }

    #[test]
    fn failed_close_and_restore_are_reported_alongside_the_original_result() {
        let mut report = Report::from(Outcome::Private);
        report.reception = Some(Reception::DirectReady);
        report.sync = DeviceSync::Confirmed;
        report.close = ScreenClose::ChannelClosed;
        report.retirement = Retirement::AckTimeout;
        report.restore_unconfirmed = true;
        let message = cleanup_message(report).unwrap();
        assert!(message.contains("通道已断开") && message.contains("回执超时"));
        assert!(message.contains("Wi-Fi") && message.contains("投屏状态"));
        assert!(
            print_outcome(Check::ListenDirect, report.outcome)
                .unwrap_err()
                .to_string()
                .contains("敏感窗口")
        );
    }

    #[test]
    fn only_direct_commands_can_authorize_a_wifi_change() {
        for mode in [
            Check::Status,
            Check::Probe,
            Check::Inspect,
            Check::View,
            Check::Listen,
            Check::Receive,
            Check::InspectGroup,
        ] {
            assert!(!mode.allows_direct());
            assert_eq!(mode.reserves_transfer(), mode == Check::InspectGroup);
        }
        for (mode, name) in [
            (Check::ListenDirect, "listen-direct"),
            (Check::ReceiveDirect, "receive-direct"),
            (Check::RelayDirect, "relay-direct"),
            (Check::MainDirect, "main-direct"),
        ] {
            assert!(mode.allows_direct());
            assert_eq!(serde_json::to_value(mode).unwrap(), name);
        }
    }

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
        for mode in [
            Check::Status,
            Check::Probe,
            Check::Inspect,
            Check::View,
            Check::Listen,
            Check::Receive,
            Check::InspectGroup,
            Check::ListenDirect,
            Check::ReceiveDirect,
            Check::RelayDirect,
            Check::MainDirect,
        ] {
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
            let response = if mode == Check::InspectGroup {
                Outcome::GroupChecked {
                    server_id_present: false,
                    group_address_present: true,
                    static_hint: false,
                }
            } else if matches!(
                mode,
                Check::Probe | Check::ListenDirect | Check::RelayDirect | Check::MainDirect
            ) {
                Outcome::WfdOptions {
                    media_parameters: MediaParameters::NonEmpty,
                    greeting: Greeting::Authentication(Authentication::MiPlay),
                }
            } else if matches!(mode, Check::Inspect | Check::Listen) {
                Outcome::WfdQuery {
                    media_parameters: MediaParameters::Empty,
                    offer: mi_core::features::desktop::Offer {
                        tcp_video: true,
                        protection: true,
                        ..Default::default()
                    },
                }
            } else {
                Outcome::NoPhone
            };
            let mut report = Report::from(response);
            if matches!(mode, Check::RelayDirect | Check::MainDirect) {
                report.reception = Some(Reception::DirectReady);
                report.sync = DeviceSync::Replied;
                report.sync_details.frame = Some(SyncFrame::Sdk);
                report.controls.first = Some(ControlKind::HandoffPrepare);
                report.controls.relay = Some(if mode == Check::MainDirect {
                    RelayStatus::MainQueued
                } else {
                    RelayStatus::OpenQueued
                });
            }
            if mode == Check::ListenDirect {
                report.reception = Some(Reception::DirectReady);
                report.sync = DeviceSync::Confirmed;
                report.close = ScreenClose::Failed;
                report.retirement = Retirement::AckTimeout;
                report.restore_unconfirmed = true;
            }
            reply.send(report).await.unwrap();
            assert_eq!(result.await.unwrap().unwrap(), report);
        }
        let detached = tokio::task::spawn_blocking(move || {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, ep.port)).unwrap();
            stream.set_read_timeout(Some(IPC_AUTH_TIMEOUT)).unwrap();
            let reader =
                authenticate_client(&mut stream, &ep.token, false, false, false, &[], true)
                    .unwrap();
            writeln!(stream, "\"view\"").unwrap();
            (stream, reader)
        })
        .await
        .unwrap();
        let Some(DaemonCommand::DesktopCheck {
            check: Check::View,
            reply,
        }) = tokio::time::timeout(IPC_AUTH_TIMEOUT, rx.recv())
            .await
            .unwrap()
        else {
            panic!("viewer did not reach daemon");
        };
        assert!(!reply.is_closed());
        drop(detached);
        tokio::time::timeout(IPC_AUTH_TIMEOUT, reply.closed())
            .await
            .unwrap();
        assert_eq!(snapshot.lock().unwrap().pending_send_files.len(), 1);
        stop.send(true).unwrap();
        srv.await.unwrap().unwrap();
    }
}
