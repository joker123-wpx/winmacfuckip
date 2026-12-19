# Windows 构建与使用

> 本项目在 macOS 上开发。Windows 代码已通过 `cargo check --target x86_64-pc-windows-msvc --lib`，但**尚未在真实 Windows 机器上运行验证**。下面是可直接照做的打包与使用步骤。

## 方式 A：GitHub Actions 自动打包（推荐）

github.com 对 `.github/workflows/` 的修改要求 Token 具备 `workflow` scope。当前推送 Token 只有 `repo` 权限，所以现成的工作流放在 `docs/ci/build.yml`，尚未激活。启用方式二选一：

- **网页启用**：仓库页面 Add file → Create new file → 路径 `.github/workflows/build.yml` → 粘贴 `docs/ci/build.yml` 内容 → Commit。
- **命令行启用**：给 Token 加 `workflow` scope 后执行：

  ```bash
  mkdir -p .github/workflows && cp docs/ci/build.yml .github/workflows/build.yml
  git add .github/workflows/build.yml && git commit -m "ci: enable Windows build" && git push
  ```

启用后工作流会在 `windows-latest` 上自动执行 `cargo build --release`，并把 `Mira-Windows-x64.zip` 作为 Artifact 上传。

1. 打开仓库的 **Actions → build**，选择最新一次运行。
2. 页面底部 **Artifacts** 下载 `Mira-Windows-x64`。
3. 解压得到 `Mira.exe`，双击运行（无需安装）。

手动触发：Actions 页面选 `build` → `Run workflow`。

## 方式 B：在 Windows 本机构建

前置：

1. 安装 [Rust](https://rustup.rs)（`rustup-init.exe`，默认 stable MSVC 工具链）。
2. 安装 **Visual Studio Build Tools**，勾选「使用 C++ 的桌面开发」（含 MSVC v143 与 Windows 10/11 SDK）。
3. 安装 Git（可选，用于 `git clone`）。

在 PowerShell 中：

```powershell
git clone https://github.com/joker123-wpx/winmacfuckip.git
cd winmacfuckip
powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1

# 或手动：
cargo build --release
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item target\release\mira.exe dist\Mira.exe
Compress-Archive -Force dist\Mira.exe dist\Mira-Windows-x64.zip
```

产物：`dist\Mira-Windows-x64.zip`（内含 `Mira.exe`，约 9 MB）。首次构建需要下载并编译依赖，约 3–8 分钟。

开发运行：`cargo run --release`。

## 使用

1. 把 Mac 与 Windows 电脑连到**同一个 Wi-Fi / 局域网**。
2. 两台都打开 Mira。Windows 首次运行弹出 Windows Defender 防火墙提示时，勾选**专用网络**并允许访问；否则对方发现不到你或无法传文件/看屏幕。
3. 自动发现：1–2 秒内会出现在对方「附近设备 / 发送到」列表。
4. 未发现时手动添加：在对方「设置」页查看「本机地址」，例如 `192.168.1.8:47890`；在 Windows 的「添加设备」里输入这个地址，或命令行 `--peer 192.168.1.8:47890`。
5. 传文件：选中设备 → 拖入/选择文件 → 发送 → 接收端确认，默认保存到 `下载\Mira`。
6. 远程控制：
   - **Windows 被 Mac 控制**：Windows 端点「屏幕 → 开始共享」；Mac 端点「控制」；Windows 弹窗点「允许控制」。Windows 作为被控端无需额外权限，直接在画面上移动/点击/输入即可。
   - **Mac 被 Windows 控制**：Mac 端点「屏幕 → 开始共享」，并在 **系统设置 → 隐私与安全性 → 辅助功能** 中允许 Mira（若从终端启动则允许终端）；Windows 端点「控制」，Mac 点「允许控制」。若 Mac 未开辅助功能，仍能看到画面，但鼠标键盘不会生效，Mac 共享页顶部会显示「去开启」。

## 常见问题

- **Windows 防火墙 / 网络**：确保网络配置文件为「专用网络」，或手动在「Windows 安全中心 → 防火墙和网络保护 → 允许应用通过防火墙」中允许 `Mira.exe`（专用）。端口：TCP 47890（被占用时自动尝试 47890–47910）、UDP 47891（发现）。
- **公司 Wi-Fi 禁止广播**：使用「添加设备」/ `--peer` 手动 IP 连接，不依赖 UDP；两台电脑仍需 IP 互通。
- **无法控制管理员窗口**：Windows 的 UIPI 限制普通进程向管理员窗口发送输入。请右键以管理员身份运行 `Mira.exe`，或不要以管理员身份运行目标程序。
- **杀毒 / 安全软件拦截**：本项目未做代码签名（无证书），SmartScreen 可能提示；请核对来源后选择「仍要运行」。如果注入被拦截，请允许或临时关闭对应拦截。
- **Mac 能看 Windows 但不能控制**：确认 Windows 端没有报错提示、当前没有处于 UAC 安全桌面/锁屏（这些界面无法被普通进程注入）；尝试以管理员运行 Mira。
- **系统缩放 / 多显示器**：输入坐标按被共享显示器的物理区域映射，包含负坐标的扩展屏布局；Windows 端会自动启用 Per-Monitor DPI 感知。若外接屏有特殊缩放，请以实机测试结果为准并反馈。
- **文件哈希/加密**：当前版本不做传输加密与内容校验，仅适合可信局域网。

## 命令行参数

```text
mira.exe --name "工作室的 PC" --port 47890 --udp-port 47891
mira.exe --peer 192.168.1.8:47890
mira.exe --download-dir "D:\MiraInbox"
mira.exe --no-discovery
```

`MIRA_INPUT_DRY_RUN=1` 只用于自动化测试（不注入真实输入）。
