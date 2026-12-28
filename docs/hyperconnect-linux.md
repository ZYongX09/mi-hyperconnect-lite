# 小米互联服务 2.0.6.644：Linux 同方案移植评估

结论：**保留现有 Rust 守护进程，优先复用与手机通信的业务协议，不移植 Windows 宿主。** 局域网发现、文件互传、剪贴板匹配度最高。投屏能复用一部分媒体技术，但不能把标准解码能力等同于手机已经允许投屏。只移植 Electron 界面不会得到互联能力。

本报告只针对所列的一个 x64 安装包。没有运行 Windows 代码、连接在线账号、尝试绕过认证或在 Windows 真机上录制交互。以下“已见”指包内静态证据；“可行”是工程判断，不代表已完成移植。文中的“同方案”指相同业务通道、媒体或交互模型，**不是**把 Windows DLL 直接加载到 Linux，也不是声称网络报文完全相同。

## 1. 样本与可信度

| 对象 | 识别信息 |
| --- | --- |
| 安装程序 | `HyperConnect_AI.exe`，PE32+ x64，427553080 字节，文件版本 `2.0.6.644` |
| 安装程序 SHA-256 | `5ae23842c02470c95a18ddbd507d606ce5bca9c61295637cc06174ab1358befa` |
| 应用容器 | 主 7z 在文件偏移 9162099，长度 404727925；单独的 DuiRes 安装器界面不是互传界面 |
| `resources/app.asar` | 94423936 字节，SHA-256 `59a36382ed1e93bb3f4e6618bd3b23ed6f7920a9059da3b3e28ca90bbc6122a3` |
| Electron | `package.json` 为 `2.0.6-644.production`，入口 `dist-electron/quickLock.js`；业务主包 `dist-electron/main.js` |
| 原生宿主 | `resources/native-interconnect/win32/manifest.json` 声明 `@mi/native-interconnect-win32`、`1.2.0-43`、`protocolVersion: 1.0`、`MiPcContinuity.exe`。这是本机宿主接口版本，不是手机协议版本。 |

核对了主进程脚本、渲染主包、样式、账号、收件和发送组件的 ASAR 内部摘要。67 个外置伴随文件中，11 个 DLL / Node 插件与包内声明有差异，其中解析器对 `DataStorage.dll` 提示可能是打包后签名。没有把这些文件当作可信执行依赖。摘要是样本定位，不是厂商签名或完整供应链的验证。本 fork 仅收录了提取或渲染的 [31 张可选界面图片](../artwork/hc644/)。安装包、ASAR、脚本副本、原生模块和分析数据库均未提交。

## 2. 先分开三层

1. **交互层**：发送面板、账号、设置、通知卡片是独立的前端组件。`MidropNotificationController` 接收 `transferArrived` 并根据操作标识处理 `respondToTransfer`；显示窗口与传输任务是不同对象。适合用 egui 等价实现，无需随轻量版分发 Electron。
2. **本机接口**：`nativeHostLauncher` 在 Windows 查找捆绑宿主，并提供注册表回退。`MiPcContinuity.exe` 导入 `MiSmartShareDLL.dll`；后者导入 `micontinuity_sdk.dll`、`miexpress.dll`、`dist_clipboard.dll`。`micont_service.exe` 则导入 `micont_rtm.dll`。依赖关系不等于运行时调用顺序。保留轻量版的 `DaemonCommand` / `DaemonEvent` / `DaemonSnapshot`；不要把 `interconnect.*` 本机方法名当成发给手机的网络指令。
3. **跨设备部分**：用现有已认证的会话、服务选择和事件流承载功能。无线连接、文件管理器、剪贴板、视频渲染及窗口权限必须适配 Linux。官方应用包中另有 macOS、诊断和 `MockInterconnectService` 路径，不能据这些路径宣称 Windows 或 Linux 实机已支持。

对 `dist-electron/main.js` 的双引号字面量和 `MiSmartShareDLL.dll` 的 ASCII 名称做同名对照，限定 `interconnect.` 后 3–49 个英文字母，分别得到 77、45 个不同名字，重合 43 个。**不是 43 个独立功能**：包括事件、通知和状态。没匹配到也不证明功能不存在，可能由另一个组件、平台分支或运行时拼接提供。

## 3. 哪些可以沿用

| 功能 | 包内直接证据 | Linux 判断和待验证点 |
| --- | --- | --- |
| 局域网发现、设备列表、恢复 | `micont_rtm.dll` 中 `_lyra-mdns._udp.local`；原生 `listDevices`、`deviceListChanged`；主进程分开合并实时设备和历史元数据 | **同路线，已有基础。** 复用 mDNS 监听及已连接会话，历史只补充名称或型号，不成为可直接发送的目标。检验切网、换 IP、同名手机和账号切换。 |
| 双向互传、多文件、进度、拒收 | `miLyraShareTransfer`、`ExpressChannelManager` 导入；原生有 `sendFileTransfer`、`transferArrived`、`respondToTransfer`、`transferProgress`、`cancelReceiveTransfer` | **同路线，现有主链路已实现。** 先给轻量版事件补任务 ID，再做按任务取消、进度卡片与完成后打开目录；当前全局快照不能准确指代多个并发任务。前端存在取消动作不代表今日轻量版已能远程取消。 |
| 传输用临时网络 | `WlanGetAvailableNetworkList`、`WlanConnect`、`WlanDisconnect`、`WlanSetProfile`；运行时另有 `WiFiDirectAdvertisementPublisher` 标识 | **相同目标，不同系统接口。** Linux 已有 NetworkManager D-Bus 临时 SoftAP 客户端；只在确有需要时切换、结束后恢复。它不是完整 Wi-Fi Direct GO，也不是同时保有两条无线链路。单网卡要验证长传输、取消和手动切网后不抢回网络。 |
| 文字、图片剪贴板 | `dist_clipboard.dll` 有 `universalClipboard`、`text/universal`、`CF_DIB`；导入 Win32 剪贴板监听、读写和 OLE 函数 | **业务通道可复用。** 轻量版已有文本和图片，桌面侧为 `arboard`。在 Niri 应优先评估 `ext-data-control-v1`、其次 `wlr-data-control`，不支持时回退 X11。验收含原生 Wayland 客户端、XWayland、回环去重和大图上限。 |
| 文件、富文本剪贴板 | `FileGroupDescriptorW`、`FileContents`、`CF_HDROP`；轻量版 `ClipboardContent` 有 HTML 和文件列表 | **部分可复用。** 文件引用和延迟取数不能直接映射成 Windows OLE 对象；可用 Linux 文件 URI 与受限缓存适配。先验证真正发生粘贴时才取数、目标目录和授权、取消和过期清理，不能把本机路径无条件提供给其他设备。 |
| 文件管理器入口、拖放 | `MiDropShellExt.dll` 引用 `MiPcContinuity.exe`，后者和主包均有 `--miclaw-file-transfer`；发送组件接收文件列表 | **入口要替换。** 轻量版已有 `--send-ui` 和拖放；桌面菜单按文件管理器支持接入 Desktop Entry、Nautilus、Dolphin 或 Thunar。不要加载 Shell 扩展。 |
| 接收、进度和状态通知 | `AdaptiveNotificationCard` 包含 Windows / macOS 分支，支持操作、进度、关闭；主包有按任务更新通知的逻辑 | **交互模型可直接沿用。** Linux 已还原手动收件；传输中和剪贴板提示未新增独立桌面卡片。进度更新应合并，不能堵塞确认队列。可用同应用卡片或桌面通知做非交互提示，但通知丢失不能等同于用户同意。 |
| 添加设备二维码与登录 | `requestAddDeviceQr`、`addDeviceQrStatusChanged` 和 `syncAccount` 分别存在；`accountLogin` 为独立面板 | **不是同一个二维码。** 当前仅复用原有账号扫码登录。设备绑定另需官方允许的设备授权流程、到期与撤销处理。不能把扫码登录成功视为绑定成功。 |
| BLE 邻近发现 | `micont_rtm.dll` 导入蓝牙设备枚举，另有 BLE 广播扫描与发布对象名 | **可用 BlueZ 做相同类型的发现，不能证明报文兼容。** 必须验证手机广播类型、设备与账号匹配规则、硬件支持；不应把任意附近设备列成已连接设备。 |
| 妙享桌面、手机投屏与音频 | `openSharedDesktop` 走 Lyra CAST 主屏控制；`MiScreenShare.exe` 使用手机在主屏创建消息中返回的端口和 `libmirror` 的 WFD 接收端，FFmpeg 解码、SDL2 显示 | **已实现并隔离验证一条视频路径，尚未真机验收。** [Linux 主屏实验](shared-desktop.md)仅支持明确匹配的单连接 TCP 交织视频；实际手机的传输选择、授权流程和媒体保护要求未知。不含音频、键鼠或应用副屏。 |
| 最近应用、独立应用窗口、跨屏拖放 | 两侧 `getRecentApps`、`openRecentApp`，原生还有 `duo.screen.ProtoRecentApps`、`GetMirrorFileDropBusiness`、`RegisterDragDrop` | **部分可复用。** 先验证手机授权后的应用清单，再验证按应用创建显示会话、焦点、手势和拖放。桌面侧可用普通 Wayland 窗口；没有证据支持仅靠本地启动应用包名即可实现。 |
| 一键上网、手机热点、响铃 | 主包非模拟代码存在 `requestHotspot`、`enableHotspotAutoConnect`、`ringDevice`；原生有网络协同与设备响铃业务导出，但本次未找到这些同名 RPC | **需额外验证。** 临时文件热点设置为非默认路由，不能直接复用为共享上网；还需手机同意、流量和漫游保护、恢复原路由。响铃要区分本地设备命令和云端查找。 |
| 手机通知同步 | 有手机来源识别、转发去重、路由及 `CreateRelayMessageBusiness`；未证实所有消息均走局域网 | **显示端可做，来源未定。** 可用桌面通知服务；先确认手机的授权、订阅与撤销，默认隐藏验证码、私密正文及锁屏内容。不等同于轻量版自己的传输提示。 |
| 平板扩展屏、键鼠共享、跨设备相机 | 观察到 `padExtension`、`keyboardMouseShare`、`distributedCamera` 等能力字段和部分 UI；轻量版已有相机服务常量 | **同方案证据不足。** 虚拟显示器、输入权限、视频设备发布需要分别评估合成器、Portal / PipeWire 及虚拟设备。录屏不等于扩展屏，能力位不等于工作实现。 |
| 云相册、笔记、查找、超级小爱 | `micloud:gallery:listPhotos`、云服务工具和独立助手模块，应用包含大量非互联业务 | **属于独立服务集成。** 要有面向客户端的受支持接口、授权、地区和服务端能力，不能从互传会话推导。不建议塞进常驻轻量守护进程。 |
| 跨设备解锁 | 帮助、反馈中有对应文字，未确认 Windows 的完整授权实现 | **不能直接移植。** 桌面登录和锁屏使用不同的系统信任边界，不能将设备在线、已配对或单条消息当作登录授权。 |

## 4. 对当前 fork 最有价值的细节

- **文件列表不是历史设备列表。** `listFileTransferDevices()` 先查实时设备，在同一账号上下文取历史记录，合并函数按实时数组遍历。普通历史列表上限常量为 20、时间窗口为 4320 小时；互联资格分支有例外。不能把它当成对历史地址持续重连 180 天的依据。轻量版目前只在内存中短暂保存已认证线索，保持不变。
- **确认优先于进度。** 官方按 `operationId` 保存确认上下文；轻量版有独立一次性响应器与超时。若补充 Linux 进度卡片，应把进度和终态绑定到任务，先实现同名文件并发、取消与终态去重，再开放可操作通知。
- **优先级**：先验证现有单网卡恢复、双向互传与断线，再做原生 Wayland 剪贴板和按任务进度。投屏建议作为按需启动的单独模块，先验证手机授权后能否收到首帧，再考虑音频、控制、最近应用。没有测得官方客户端的内存、带宽或兼容率。

## 5. 核对位置

以下为原文件偏移，不是运行时地址。PE 用十六进制；JS 为解包后的 UTF-8 字节偏移（十进制），不是重排过的行号。

- `dist-electron/main.js`（SHA-256 前缀 `dc5522baa14b88db596d`）：`InterconnectService.ts` 195684，打开桌面 200863，最近应用 201657，热点 203129，响铃 203488；`deviceHistory.ts` 220473，实时列表合并函数 217516，互传设备查询 5752386；`MidropNotificationController.ts` 228189，收件处理 233787，热点确认 235189，通知定位 5860426。测试服务在 292589，未把其模拟成功当作生产行为。通知来源路由 6746240。
- `MiSmartShareDLL.dll`（`518d45e56e48`）：`miLyraShareTransfer` `0x400a40`，`interconnect.listDevices` `0x42a500`，`transferArrived` `0x42e7d8`，`respondToTransfer` `0x42d772`，`transferProgress` `0x42bae8`，`openSharedDesktop` `0x430370`，`openRecentApp` `0x430220`，`getRecentApps` `0x430240`，`requestAddDeviceQr` `0x3fe8b4`。
- `micont_rtm.dll`（`4667da97c1b7`）：`_lyra-mdns._udp.local` `0x961df8`、`BluetoothLEAdvertisementWatcher` `0xa0dc7f`、`WiFiDirectAdvertisementPublisher` `0xa19f88`。
- `dist_clipboard.dll`（`f9a27fa4288e`）：`universalClipboard` `0x1dd950`，`text/universal` `0x1dd988`，`FileGroupDescriptorW` `0x1e6ef8`，`FileContents` `0x1e6fe7`。`MiScreenShare.exe`（`68078d046567`）可见 `avcodec_send_packet`、`avcodec_receive_frame`、`SDL_CreateRenderer`、`GetMirrorClientEx` 实际导入；`libmirror.dll`（`f6b209de1250`）的 `rtsp://` 为 `0xe1680`，`RTP/AVP` 为 `0xe3896`，只支持媒体协议候选判断。
- 轻量版：[服务名](../crates/proto/src/lib.rs)、[设备发现](../crates/core/src/transport/discovery.rs)、[临时网络](../crates/core/src/transport/p2p_linux.rs)、[恢复](../crates/app/src/daemon/recovery.rs)、[收件](../crates/core/src/features/mishare/receive.rs)、[发送](../crates/core/src/features/mishare/express.rs)、[剪贴板](../crates/core/src/features/clipboard/mod.rs)、[系统读写](../crates/app/src/daemon.rs)、[CAST 通道](../crates/core/src/session/handle.rs)。

上表的初步评估与后续主屏实验应区分：单靠导入和字符串不能确认协议，后续已结合调用点、消息处理器和隔离环回验证了[部分主屏链路](shared-desktop.md)。界面复现说明见 [桌面外观与本地素材](desktop-ui.md)。
