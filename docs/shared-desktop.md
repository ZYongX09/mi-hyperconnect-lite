# 妙享桌面：Linux 原生主屏实验

**能在隔离环境接收并显示合成视频，尚未通过小米手机端到端验收。** 这是本 fork 的显式命令行实验，不是上游发行版功能。只做手机主屏，不是最近应用、独立应用副屏或平板扩展。没有 ADB、第三方投屏服务器、Windows 二进制或安卓伴侣程序。

## 使用前

使用自己有权操作的手机和可信局域网。两端登录同一账号，手机开启「设备互联」和「妙享桌面」，保持解锁。只接受当前后台内唯一已认证的在线手机；不从历史记录挑设备，不猜端口，不切 Wi-Fi，不更改自动收件、剪贴板或电脑互传设置。**普通 TCP 媒体本身不提供链路加密，不能把 CAST 身份认证当成媒体加密。** 不要在公共网络或有敏感内容时试用。

三个命令都要求运行中的后台和命令指向同一个可执行文件。检查命令不会启动或接管后台。若要试用不同构建，先结束文件传输，再从托盘退出旧后台；用新构建的 `./mi-hyperconnect --daemon` 启动，在其目录另开终端执行以下命令。不要同时运行两版后台。退出实验后台后可重新启动原版。

### 只看能力，不申请屏幕

```sh
./mi-hyperconnect --desktop-check status
```

只读取已有会话中的手机身份、CAST 服务、开关、通用电脑支持和连接状态。未找到手机时先恢复普通互联连接。缺少能力字段也会被拒绝。检查通过不代表手机已授权。

### 检查媒体入口，不播放

```sh
./mi-hyperconnect --desktop-check probe
```

**会向手机申请一次主屏**，可能弹出录屏授权，请在手机上决定是否允许。只在收到有效的主屏创建通知后，连接同一已认证手机返回的端口。读到首个 Wi-Fi Display（WFD）`OPTIONS` 即结束，不回复该请求、不协商播放。附加媒体参数只报告是否存在。此操作不要求安装播放器。

### 观看主屏（可选）

```sh
./mi-hyperconnect --desktop-check view
```

**这是独立的一次真实申请**，不要求先运行 `probe`。先启动同目录的 `mi-hyperconnect-player`。初始黑色窗口只表示正在准备；播放器就绪、会话仍有效才申请手机主屏。窗口标题从「妙享桌面 · 正在连接」变为「妙享桌面」表示首帧已提交显示。按 **Esc**、关闭窗口或结束调用命令可停止。窗口装饰由桌面环境决定。当前只看视频，不播放声音、不录制、不回传键鼠或文字、不请求解锁。

- 仅支持普通单连接 TCP 交织模式，WFD 声明 AVC/H.264，分辨率限 640×480 和 1280×720，RTP 负载类型 33，MPEG-TS 每包 188 字节。独立播放器能解码 HEVC 测试流，不等于已实现手机 HEVC 协商。
- 主屏含附加媒体参数，或对方查询未支持的保护、多路 TCP、MPT 等能力时停止。查询某能力不代表手机强制使用它；目前不冒充支持、不自动协商降级、不改用另一种投屏。即便 `probe` 成功，`view` 也可能在这里停止。
- 授权等待不会被普通状态码或建屏通知覆盖。拒绝、锁屏、敏感窗口、隐藏主屏、链路迁移、账号变化和客户端断开均会停止。没有自动重试。收到过等待状态时，即使手机随后允许，也可能需要用户重新发起。
- 播放器准备最多 75 秒；CAST 开通最多 12 秒，等待主屏创建最多 25 秒，TCP 建连最多 4 秒，探测首包最多 5 秒，观看模式的 WFD 协商最多 12 秒，首帧和媒体空闲各 10 秒。观看从播放器就绪起最多 30 分钟。结束时尝试发送关闭主屏动作并回收 CAST；本地清理成功不等于手机确认关闭。如果有异常，请核对手机上的投屏状态。

## 构建与自检

在仓库根目录按 [README](../README.md) 安装 Rust 构建依赖。仅 `view` 需要 C 编译器、`pkg-config`、系统动态库及开发头文件：`libavformat`、`libavcodec`、`libavutil`、`libswscale`、`sdl2`。Arch Linux 实测 `ffmpeg` 与 `sdl2-compat`。标准 Rust 构建和常驻服务不链接这些媒体库。

```sh
cargo build --release --locked
./scripts/build-desktop-player.sh target/release/mi-hyperconnect-player
```

脚本只创建新文件，不替换旧版。升级请用新的版本目录。播放器必须是主程序实际目录下可执行的普通文件，不能是符号链接或有 setuid/setgid 位；文件和目录各级必须属于自己或 root，且组和其他用户均不可写。不要放在公共临时目录或给目录加全员写权限。系统库大版本升级后需重新编译播放器。

不需要手机的测试：

```sh
cargo test --locked -p mi-proto messages::mirror::desktop
cargo test --locked -p mi-core features::desktop
cargo test --locked -p mi-hyperconnect desktop
```

## 实现与证据边界

Windows 2.0.6.644 的主屏入口为 `openSharedDesktop`。静态追踪表明，本机 JSON-RPC 和窗口消息由宿主处理；发给手机的是同账号 Lyra 的 `com.xiaomi.mirror:cast` 业务帧。打开和关闭均为带毫秒时间的主屏动作；并非对固定的 RTSP 地址发起请求。手机下发主屏配置和端口后，电脑主动连 TCP，手机先发 WFD `OPTIONS`。普通分支再做能力查询、参数选择、`SETUP`、`PLAY`，随后在同一连接接收交织包。Windows 库也有其他传输和保护分支，不能据此断言某台手机会选择普通 TCP。

[主屏消息](../crates/proto/src/messages/mirror/desktop.rs)、[控制状态机](../crates/core/src/features/desktop.rs)、[WFD 协商](../crates/core/src/features/desktop/sink.rs)、[RTP 校验](../crates/core/src/features/desktop/rtp.rs) 和 [独立播放器](../scripts/desktop-player.c) 分开实现。播放器只从匿名管道读媒体，不接收 URL、账号、手机地址或文件路径。独立鉴权 IPC 只返回简短结果。反馈时只需提供命令名称和结果文字，不要上传账号目录、IPC 文件、抓包、原始会话参数或真实屏幕内容。

隔离测试在本机回环地址使用合成 WFD 发送端，经过实际 Rust 接收器、FFmpeg 和 SDL2，在 X11 和独立 Niri/Wayland 中分别比对变化画面与关闭后的窗口。测试不包含真实 Lyra、手机系统授权、官方 Android 发送端或受保护内容；也未覆盖所有机型限制与多屏会话仲裁。
