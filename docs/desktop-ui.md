# 桌面界面与本地图片

这是非官方 Rust 轻量版。版本号沿用工作区，使用 `mi-hyperconnect --version-verbose` 区分不同构建。不要用上游同版本下载包覆盖本 fork。项目仍能在不安装小米软件、不导入图片时独立运行。

## 从本地安装包导入图片（可选）

仅用于有权使用的本地副本。Linux 需要 Python 3.11+、`7z` 和 `rsvg-convert`，在项目根目录运行：

```sh
python3 scripts/import-hyperconnect-art.py "$HOME/Downloads/HyperConnect_AI.exe"
```

只支持 [评估报告](hyperconnect-linux.md) 所列 x64 2.0.6.644 样本。脚本按安装包和 ASAR 摘要固定版本，在 `${XDG_DATA_HOME:-$HOME/.local/share}/mi-hyperconnect-lite/artwork/hc644/` 生成本地 PNG。不会运行安装包、前端脚本或 Windows 插件。已有旧版素材时，在命令末尾添加 `--add-missing`，只补齐缺失图片，不覆盖已有文件。该目录不属于本仓库的 MIT 许可分发物，请勿提交。

原生窗口和托盘分别使用 `launcher.png`（`smart_share.ico` 中与主程序资源相同的 256px 帧）、`transfer.png`（`midrop_logo.ico` 的 256px 帧）和 `tray.png`（`resources/tray/tray-icon.png`，48px）。菜单的打开与发送操作分别选用应用和互传图标。Linux 应用菜单可将个人 `.desktop` 文件的 `Icon=` 设为 `launcher.png` 的绝对路径；Wayland 按 app-id 查找图标的桌面还可在用户图标主题中注册 `mi-hyperconnect`、`mi-hyperconnect-update`、`mi-hyperconnect-send` 和 `mi-hyperconnect-receive`。导入脚本不改桌面配置。

进程按需读取图片，缺失或无效时使用本地绘图。要恢复默认绘图，可将个人 `hc644` 素材目录移出 `artwork`，再重新打开界面。无需改系统字体。账号页不提供官方密码输入框，也不加载官方登录网页，仍使用轻量版原有的扫码流程。

## 演示和日常使用

| `--preview-step` | 示例 |
| --- | --- |
| 1、11 | 已登录账号、演示二维码（不能登录） |
| 2、3 | 首次配置、启动汇总 |
| 4、7、9 | 诊断示例、更新示例、Star 提示 |
| 5、6 | 可编辑的发送队列、带预选文件的独立发送窗口 |
| 8 | Linux 手动收件确认；Windows 保留原有 Star 演示 |
| 10、12、13 | 互联设置、通用、关于与帮助 |

```sh
mi-hyperconnect --preview-step 8
mi-hyperconnect --preview-step 6
mi-hyperconnect --preview-step 10
```

每次单独运行一条。预览使用合成数据，不代表真实设备、速度或当前开关状态。正常使用时，`--settings` 打开设置；`--send-ui` 可添加文件、文件夹、拖入文件或点击设备球选择文件；`--send-ui <文件路径>` 显示独立发送窗口。切换版本前先结束传输，并在托盘退出旧后台，以免两个不同版本共享同一 IPC 和账号配置。Linux 后台接管保留旧程序文件，不等于能同时运行两个版本。

## 核对基准与差异

- Linux 收件按 `AdaptiveNotificationCard-DplTvt01.js` 的 **Windows** 分支绘制，而不是同包内的 344 宽 macOS 毛玻璃卡片。白色、圆角 16、宽 328、内容边距 16、图标 48、角标 16、标题 14/22、来源 12/20，分隔线位于 y=76，动作行从 x=80 开始，“接收”在前，“拒绝”在后，鼠标移入时右侧出现关闭按钮。单行来源、带两个动作的高度由内容计算为 `16 + 48 + 12 + 1 + 12 + 22 + 16 = 127`；宿主初值 132 只是测量前的估计。
- 官方允许使用传入的缩略图。轻量版的收件清单没有等价的可信缩略图和动态照片分类，使用文件类别图；同类照片或视频可显示数量，混合批次回退为文件。长设备名省略，悬停可看发送者、首个文件、大小和剩余时间。保留 500 ms 防误触、60 秒总时限、对端取消和异常时拒绝；没有照搬官方无期限等待。
- 预选文件窗口按 `fileTransferSend-C3SxFSv6.js` 布局：840×500、左栏 240、图标 88、设备单元 112、列距 32、最多四列、底栏 58、“完成”按钮 84×28。文件名最多三行。轻量版没有可靠的官方同账号头像或机型图数据，用类型图和真实连接状态，不把所有设备标为“我的”。普通发送窗口额外保留可编辑队列、刷新和诊断。
- `accountLogin-B7Ek89yI.js` 的 Windows 面板为 480×608、二维码区域 220。设置按 `index-Gip6Zao7.js` 分组和控件样式组织，窄窗退为顶部导航。未实现的 Windows Shell 菜单和后台提示不在 Linux 显示为可用开关。Windows 原生 Win32 收件绘制不在这次 Linux 改版范围内。
- 上述尺寸为逻辑像素。Linux 字体、渲染器、合成器阴影、缩放和 Windows 原生截图可能不同，没有 Windows 逐像素金图比对。

## Niri 可选定位规则

[示例规则](niri-receive.kdl) 只匹配 `mi-hyperconnect-receive`，按工作区右下角各留 20 逻辑像素，其他窗口不受影响。普通 Wayland 应用不能保证自行定位；不加载规则时由合成器放置。示例没有修改全局模糊或透明度。将该文件放入自己的 Niri 配置目录后，可在**个人维护**的 `config.kdl` 末尾加入 `include "niri-receive.kdl"`，用 `niri validate` 核对。不要修改由桌面 Shell 重新生成的文件。移除该 include 即恢复默认定位。

隔离的 Niri 26.04、1280×800、比例 1 下，加载示例后的实测收件窗口为 `(932,653)`、`328×127`，关闭返回拒绝，独立发送窗口 `840×500`。`open-focused false` 是合成器规则，不保证在空工作区没有其他可聚焦窗口时无焦点。
