# Mira

**局域网文件互传 · 高清屏幕共享 · 双向远程控制**  
Mac 与 Windows 之间点对点直连：拖文件、看屏幕、直接操作对方的鼠标键盘。Rust + egui，单可执行文件，扁平现代界面，无账号、无云端中转。

**下载 macOS 安装包**：[Mira-0.1.0-macOS-arm64.zip](https://github.com/joker123-wpx/winmacfuckip/releases/download/v0.1.0/Mira-0.1.0-macOS-arm64.zip) · [GitHub Release](https://github.com/joker123-wpx/winmacfuckip/releases/tag/v0.1.0)

![传输队列](docs/screenshots/01-transfer-queue.png)

> 界面预览使用演示数据；`04-remote-control.png` 中的远程桌面是设计示例画面，并非真实用户屏幕。

## 功能

- **文件互传**：同一 Wi-Fi 自动发现；支持手动 IP 连接、拖拽多文件/文件夹、发送进度、原子落盘、同名自动编号不覆盖、接收前确认（可关闭）；一次最多 2000 个文件。
- **高清屏幕共享**：流畅 720p / 高清 1080p / 原画 原始分辨率，默认 30 fps。JPEG 经 TCP 点对点直传，只保留最新帧；静态画面自动去重，仅每秒心跳一次。实测 1080p 约 29 fps、原画 3024×1986 约 15 fps（M5 Pro，本机回环）。
- **双向远程控制**：观看端默认进入「控制中」，鼠标移动、左/中/右键、拖拽、滚轮、键盘、快捷键与中文/emoji 文本输入都会发往被控端；Mac 可操作 Windows，Windows 也可操作 Mac。
- **顶部切换屏幕**：远程画面顶部点「切换屏幕」，可直接在「本机屏幕」与其它正在共享的设备之间切换，无需退回主页。
- **只看不控**：顶部「控制中 / 仅观看」一键切换；被控端可随时点「停止共享」或按 `Esc` 中断。
- **双层确认**：收到文件、收到远程控制请求时默认先询问；可在「设置」关闭确认。
- **轻量**：macOS arm64 发布包约 4.3 MB（压缩后），无运行时、无 Electron / WebView。

| 远程控制 | 顶部切换屏幕 |
| --- | --- |
| ![远程控制](docs/screenshots/04-remote-control.png) | ![切换屏幕](docs/screenshots/05-screen-switcher.png) |

| 屏幕共享 | 被控端确认 |
| --- | --- |
| ![屏幕共享](docs/screenshots/03-screen-share.png) | ![控制请求](docs/screenshots/06-control-request.png) |

| 文件请求 | 设置 |
| --- | --- |
| ![文件请求](docs/screenshots/07-file-request.png) | ![设置](docs/screenshots/08-settings.png) |

更多：[传输进行中](docs/screenshots/02-transfer-progress.png)

## 快速使用

1. 两台电脑连接**同一个局域网 / Wi-Fi**，打开 Mira。macOS 首次会请求「本地网络」「屏幕录制」权限；Windows 首次会弹防火墙提示，请勾选**专用网络**并允许。
2. 打开后会自动发现对方；若没有发现，在「设置」或侧栏看到本机地址（如 `192.168.1.8:47890`），在对方页面点「添加设备」手动输入即可。
3. **传文件**：选中目标设备 → 拖入文件/文件夹或点击选择 → 「发送文件」→ 对方点「接收」。
4. **远程控制**：
   - 被控端：进入「屏幕」→ 选择画质 → 「开始共享」。
   - 控制端：在同一页面的「附近设备」里点「控制」→ 被控端在弹窗里点「允许控制」。
   - 连接后即可在画面上移动鼠标和键盘；顶部可切换 `控制中 / 仅观看`、`切换屏幕`、全屏或断开。
   - 若看不到对方，先用对方「设置」页的本机地址手动添加。

### 权限（远程控制能否生效的关键）

| 角色 | macOS | Windows |
| --- | --- | --- |
| **被控端（共享屏幕给别人操作）** | 需开启 **屏幕录制**（出画面）+ **辅助功能**（注入鼠标键盘）。辅助功能未开启时仍能看画面，但控制不会生效；共享页顶部会出现「去开启」提示 | 无需额外权限；若目标程序以管理员身份运行，Mira 也需以管理员身份运行 |
| **控制端（观看并操作别人）** | 不需要辅助功能 / 屏幕录制 | 不需要额外权限 |

macOS 辅助功能路径：**系统设置 → 隐私与安全性 → 辅助功能**，打开 Mira（从终端运行时是启动它的终端 App）。授权即时生效，无需重启。  
屏幕录制路径：**系统设置 → 隐私与安全性 → 屏幕录制**，打开 Mira 后如无画面请重启一次应用。  
> 远程控制需要在一个可信局域网内使用。传输未加密、无账号体系；请勿在公共 Wi-Fi 上传输敏感文件或开启共享。首次连接请确认对端设备名称与 IP。

## 构建与运行

需要 Rust stable（已在 Rust 1.100 上构建）和系统 C 工具链。

### macOS

```bash
# 开发运行
cargo run --release

# 打包 Mira.app + 压缩包 → dist/Mira-0.1.0-macOS-<arch>.zip
bash scripts/bundle-macos.sh
```

- 当前工作区已附带 `dist/Mira-0.1.0-macOS-arm64.zip`（Apple Silicon，4.3 MB）；从源码重新执行上述脚本即可再生成。Intel Mac 请在 Intel 机器上执行同一脚本。
- 本地构包使用 ad-hoc 签名，适合本机运行；分发给其他 Mac 需要 Developer ID 签名 + 公证，否则对方需在「系统设置 → 隐私与安全性」中手动放行。
- 直接运行未打包的 `cargo run --release` 时，系统权限会记在启动它的终端上；需要辅助功能时请到「辅助功能」里勾选对应终端（iTerm / Terminal / 你的 IDE），或使用打包后的 `Mira.app`。

### Windows

当前 macOS 环境**无法实际运行验证 Windows 版**，因此没有伪造一个未验证的 exe。Windows 源码已通过 `cargo check --target x86_64-pc-windows-msvc --lib`，并附：

- `docs/ci/build.yml`：已准备好的 GitHub Actions 工作流；启用后自动构建 `Mira-Windows-x64.zip`（见下方「启用 GitHub Actions」）。
- [`docs/WINDOWS.md`](docs/WINDOWS.md)：本机打包步骤、依赖、防火墙与使用说明。
- `scripts/build-windows.ps1`：Windows 上一键构建脚本。

### 启用 GitHub Actions（Windows 自动打包）

GitHub 规定：修改 `.github/workflows/` 的 Token 需要额外拥有 **`workflow`** 权限，只有 `repo` 权限会被拒绝（`refusing to allow a Personal Access Token to create or update workflow ... without workflow scope`）。当前用于推送的 Token 只有 `repo` scope，所以工作流文件放在 `docs/ci/build.yml`，尚未激活。二选一启用：

1. **网页启用**：在仓库页面 Add file → Create new file，文件名填 `.github/workflows/build.yml`，把 `docs/ci/build.yml` 的内容粘贴进去并提交。
2. **命令行启用**：给 Token 增加 `workflow` scope（classic PAT 编辑勾选 `workflow`），然后：

   ```bash
   mkdir -p .github/workflows && cp docs/ci/build.yml .github/workflows/build.yml
   git add .github/workflows/build.yml && git commit -m "ci: enable Windows build" && git push
   ```

启用后：Actions → **build** → 最新运行 → 页面底部 **Artifacts** 下载 `Mira-Windows-x64`（Windows）或 `Mira-macOS`。

## 命令行

```text
mira [OPTIONS]
  --name <NAME>          本次运行的设备显示名
  --port <PORT>          首选 TCP 端口（默认 47890；占用时自动尝试后续端口）
  --udp-port <PORT>      UDP 发现端口（默认 47891）
  --peer <IP[:PORT]>     启动时手动添加设备（可重复）
  --download-dir <DIR>   接收文件的保存位置
  --data-dir <DIR>       配置 json 的保存目录
  --no-discovery         关闭 UDP 广播发现（仍可手动添加 / --peer）
  --reset-id             重新生成设备 ID
  -h, --help / -V, --version
```

- 接收文件默认保存在 `~/Downloads/Mira`，可在「设置」打开该文件夹。
- 配置保存在数据目录下的 `config.json`（设备名、确认偏好、设备 ID）。
- 发现：UDP 47891 广播（每 1.5 s，6 s 过期，只接受 `mira/1` 协议）；业务：TCP 47890（被占用时 `47890..47910` 内自动选空闲端口）。
- 手动添加的 `IP:PORT` 不依赖 UDP，可跨广播域/部分企业 Wi-Fi 使用。

## 验证情况

| 检查 | 结果 |
| --- | --- |
| `MIRA_INPUT_DRY_RUN=1 cargo test --lib` | **67 通过 / 0 失败**（协议、文件落盘、JPEG、缩放、坐标、键位、权限、dry-run 等） |
| `MIRA_INPUT_DRY_RUN=1 cargo test --test net_integration` | **17 通过 / 0 失败**（真实 UDP 发现、真实屏幕采集→观看、文件批量传输、拒绝/重试、输入转发、多观看者、恶意路径） |
| `cargo check --target x86_64-pc-windows-msvc --lib` | 通过（全 crate 类型检查，未链接/运行） |
| macOS release 打包 | 通过：`dist/Mira-0.1.0-macOS-arm64.zip`（4.3 MB） |
| 真实跨机远程控制 | **需要在两台真机上验证**：当前 Mac 未授予辅助功能权限（`AXIsProcessTrusted=false`），所以只在 dry-run 下验证了「采集→网络→注入调用」链路；macOS 注入后端编译链接通过但未实际移动鼠标；Windows 后端仅编译检查。首次在真机使用时请按上方权限表授权测试。 |

另外已知：
- 滚动锁 `ScrollLock` 在 macOS 无对应原生按键，会返回提示；`PrintScreen` 在 macOS 映射为 `Cmd+Shift+3`；`Insert` 对应 `Help`，`Pause` 对应 `F15`。
- 不传输音频；屏幕为 JPEG 流（非无损视频编码）；不支持文件夹空目录保留（空文件夹会被跳过）；不做断点续传；不加密。
- 仅实现 macOS 与 Windows 的输入注入；Linux 未支持。Windows 仅编译检查，目标环境的防火墙、杀软与 UIPI（管理员窗口）需实机确认。

## 项目结构

```
src/
  main.rs          启动、窗口配置、NetHandle 接入
  config.rs        config.json、命令行、默认路径
  model.rs         文件元数据、平台、Peer、大小/扩展名工具
  media.rs         xcap 轮询采集、并行 box 缩放、JPEG 编解码、去重/心跳、停止
  input/           可移植输入事件；macOS(CoreGraphics) / Windows(SendInput) 原生注入；权限
  net/             发现、手动握手、文件流、屏幕流、双向输入通道、协议与限额
  theme.rs / icons.rs / widgets.rs   自绘扁平主题、矢量图标、按钮/开关/分段/进度
  app/             shell、传输页、屏幕/舞台页、设置页、弹窗、远程输入采集、截图夹具
assets/             Manrope 字体、应用图标、演示画面
scripts/           bundle-macos.sh、build-windows.ps1、screenshots.sh
docs/              WINDOWS.md、界面预览图
tests/             net_integration.rs（端到端网络与采集测试）
examples/          capture_probe.rs（屏幕采集/缩放/编码基准）
```

传输协议极简版：TCP 连接内全部为 `[tag:u8][len:u32 BE][payload]`；`tag=0` JSON，`tag=1` 二进制（256 KiB 文件块 / JPEG 帧）。文件先写 `.mira-part` 临时文件再原子重命名，服务端对相对路径做穿越/非法字符清洗，同一批文件夹复用同名顶层目录或自动编号。远程输入为 JSON `{"type":"input","events":[...]}`；坐标归一化到 `0..1`，与分辨率和 DPI 无关；被控端按共享显示器几何还原为全局坐标。

## 备份 / 推送到 GitHub

仓库：<https://github.com/joker123-wpx/winmacfuckip>（SHA-256 对象格式，本地仓库已按相同格式初始化并设置 `origin`）。

```bash
# 本机完成 GitHub 登录（任选其一）后：
gh auth login                     # 或配置好 git 凭据 / SSH key 并切换 remote
git push -u origin main

# 若先要离线备份：
git bundle create ../mira-backup.bundle --all
```

源码已推送至 `main`（提交与 `v0.1.0` 标签）；macOS 安装包已作为 [GitHub Release v0.1.0](https://github.com/joker123-wpx/winmacfuckip/releases/tag/v0.1.0) 附件提供。当前推送 Token 没有 `workflow` scope，因此 GitHub Actions 需要按上文「启用 GitHub Actions」激活后才能自动产出 Windows zip；离线备份见 `dist/mira-source.bundle`。

## License

[Apache-2.0](LICENSE)。字体 Manrope 使用 SIL Open Font License 1.1；其余 Rust 依赖遵循各自许可证。
