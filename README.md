# Owl Launcher

用于发现和启动本地 Owl 项目的 Windows 桌面应用。仓库包含 Vue 前端、Tauri 后端、图标、网关配置生成逻辑及 pnpm 和 Cargo 的依赖锁文件。构建启动器不需要克隆其他 Owl 项目。

## 在 Windows x64 上重新构建

准备 Git、Node.js（本机验证版本见 `.node-version`）、pnpm（版本见 `package.json`）、Rustup、Visual Studio Build Tools 的「使用 C++ 的桌面开发」工作负载及 Windows SDK。运行应用需要 Microsoft Edge WebView2 Runtime。首次安装依赖和打包需要联网，Tauri 会按需下载 NSIS 工具。

在 PowerShell 中执行下列命令。已安装匹配的 pnpm 和 Rust 工具链时可跳过对应安装步骤。

```powershell
git clone https://github.com/bit-labs-cn/owl-launcher.git
cd owl-launcher
npm install -g (Get-Content package.json -Raw | ConvertFrom-Json).packageManager
rustup toolchain install 1.99.1-x86_64-pc-windows-msvc --profile minimal
$env:RUSTUP_TOOLCHAIN = "1.99.1-x86_64-pc-windows-msvc"
pnpm rebuild:windows
```

构建命令按锁文件安装依赖、检查 TypeScript、生成前端资源、编译 Rust 并打包。默认输出如下。

- 安装包位于 `src-tauri/target/release/bundle/nsis/*-setup.exe`。建议安装后从开始菜单启动，这样可独立于源码目录运行。
- 直接运行的程序位于 `src-tauri/target/release/owl-launcher.exe`。
- 运行测试用 `cargo test --locked --manifest-path src-tauri/Cargo.toml -- --test-threads=1`。进程测试会使用 Node.js 和本机临时端口。
- 开发调试用 `pnpm start`。单独执行 `pnpm build` 只生成前端。

## 删除源码前

1. 确认远端已包含最新提交，退出从源码运行的启动器。工作区和启动设置通常在 `%APPDATA%\cn.bit-labs.owl-launcher\config.json`。如用户目录不可写，也要检查仓库的 `dev/.run/owl-launcher/config.json`、`%LOCALAPPDATA%\cn.bit-labs.owl-launcher` 和临时目录。需要保留的配置请单独备份，里面可能含有环境变量和私人路径。
2. 若使用固定域名，运行 `sc.exe qc bitlabs-caddy` 和 `sc.exe qc bitlabs-dns` 核对服务路径。若指向待删除目录，先从已安装的启动器迁移并核对网关。源码模式默认在仓库的 `dev/` 生成网关文件，安装版通常在用户数据目录的 `dev/` 生成。也可用 `OWL_LAUNCHER_DEV_DIR` 指定独立且可写的目录。
3. 首次使用固定域名时，在「本机网关」按提示选择「安装网关」或「应用网关配置」。安装需要管理员授权、WinGet、tar 和网络，会配置 Caddy、CoreDNS 及本机解析规则。端口 53 被占用时会使用 hosts。应用配置只在已有 CoreDNS 文件时更新其服务路径。

源码仓库不包含个人配置、动态路由、第三方程序、依赖缓存或编译产物。换机后需恢复个人配置或重新选择工作区，并为被启动的项目另行准备其源码、Go、前端依赖和所需服务。
