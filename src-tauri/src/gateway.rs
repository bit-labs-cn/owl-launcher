use crate::background;
use crate::models::{GatewayRoute, GatewayStatus, ProcState};
use crate::process::EVT_GATEWAY;
use crate::scan::is_safe_domain;
use crate::state::Inner;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Runtime};

pub const DEFAULT_SUFFIX: &str = ".bitlabs.test";
const CADDY_SERVICE: &str = "bitlabs-caddy";
const FRAGMENT_NAME: &str = "owl-launcher.caddy";
const FRAGMENT_HEADER: &str = "# owl-launcher 自动生成的动态路由：每个应用启动时把固定域名指到实际端口。\n# 停止应用或退出启动器会移除对应站点；不要手工编辑，下次同步会覆盖。\n";

/// 由运行中的进程状态推导出网关条目：只有端口确认过的入口才写路由。
pub fn collect_routes(inner: &Arc<Inner>) -> Vec<GatewayRoute> {
    let suffix = suffix(inner);
    let procs = inner.procs.lock().unwrap();
    let mut routes: Vec<GatewayRoute> = procs
        .values()
        .filter(|entry| matches!(entry.status.state, ProcState::Running | ProcState::External))
        .filter_map(|entry| {
            let port = entry.status.port?;
            let domain = entry.status.domain.clone()?;
            if !is_safe_domain(&domain, &suffix) {
                return None;
            }
            Some(GatewayRoute {
                domain,
                port,
                app_id: entry.status.app_id.clone(),
                kind: entry.status.kind.clone(),
            })
        })
        .collect();
    routes.sort_by(|a, b| a.domain.cmp(&b.domain));
    // 同一个域名只保留第一条，重复站点会让 Caddy 拒绝整个配置。
    routes.dedup_by(|a, b| a.domain == b.domain);
    routes
}

pub fn render(routes: &[GatewayRoute]) -> String {
    let mut out = String::from(FRAGMENT_HEADER);
    for route in routes {
        out.push('\n');
        out.push_str(&format!(
            "http://{domain} {{\n\tbind 127.0.0.1\n\treverse_proxy 127.0.0.1:{port}\n}}\n",
            domain = route.domain,
            port = route.port
        ));
    }
    out
}

pub fn dev_dir(inner: &Arc<Inner>) -> Option<PathBuf> {
    let root = inner.cfg.lock().unwrap().root.clone()?;
    Some(PathBuf::from(root).join("dev"))
}

/// 当前配置的本机域名后缀（带前导点）。
pub fn suffix(inner: &Arc<Inner>) -> String {
    let suffix = inner.cfg.lock().unwrap().domain_suffix.clone();
    if suffix.is_empty() {
        DEFAULT_SUFFIX.to_string()
    } else {
        suffix
    }
}

/// 把后缀写给 `dev/dev.ps1` 读，保证 Caddyfile / Corefile / hosts 与启动器用同一份后缀。
pub fn write_suffix_marker(inner: &Arc<Inner>) -> Result<(), String> {
    let dev = dev_dir(inner).ok_or("还没有工作区根目录")?;
    let run = dev.join(".run");
    fs::create_dir_all(&run).map_err(|err| format!("创建 {run:?} 失败：{err}"))?;
    let path = run.join("domain-suffix");
    fs::write(&path, format!("{}\n", suffix(inner)))
        .map_err(|err| format!("写入 {path:?} 失败：{err}"))
}

fn fragment_path(inner: &Arc<Inner>) -> Option<PathBuf> {
    Some(dev_dir(inner)?.join(FRAGMENT_NAME))
}

/// 状态变化后触发同步：短防抖，避免一次启动里每个端口就绪都重启一次 Caddy。
pub fn request_sync<RT: Runtime>(inner: Arc<Inner>, handle: AppHandle<RT>) {
    if inner.shutting_down.load(Ordering::SeqCst) {
        return;
    }
    if inner.sync_pending.swap(true, Ordering::SeqCst) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(350)).await;
        inner.sync_pending.store(false, Ordering::SeqCst);
        let status = sync(inner.clone(), handle.clone(), false).await;
        let _ = handle.emit(EVT_GATEWAY, &status);
    });
}

pub async fn sync<RT: Runtime>(
    inner: Arc<Inner>,
    handle: AppHandle<RT>,
    force: bool,
) -> GatewayStatus {
    let _guard = inner.sync_lock.lock().await;

    let routes = collect_routes(&inner);
    let text = render(&routes);
    let previous = inner.last_fragment.lock().unwrap().clone();
    let Some(fragment) = fragment_path(&inner) else {
        return build_status(&inner, Some("还没有工作区根目录，无法写入网关路由".to_string())).await;
    };

    let mut message: Option<String> = None;
    let changed = force || text != previous;

    if changed {
        let dev = match fragment.parent() {
            Some(dev) if dev.is_dir() => dev.to_path_buf(),
            _ => {
                let status = build_status(
                    &inner,
                    Some("根目录下没有 dev 目录，跳过本机网关同步（需要 dev/Caddyfile 才能接管域名）".to_string()),
                )
                .await;
                let _ = handle.emit(EVT_GATEWAY, &status);
                return status;
            }
        };

        let text_for_write = text.clone();
        let fragment_for_write = fragment.clone();
        let write_result = tokio::task::spawn_blocking(move || {
            write_fragment(&fragment_for_write, &text_for_write)
        })
        .await;

        match write_result {
            Ok(Ok(())) => {}
            Ok(Err(err)) => message = Some(format!("写入动态路由失败：{err}")),
            Err(err) => message = Some(format!("写入动态路由失败：{err}")),
        }

        if message.is_none() {
            let domains: Vec<_> = routes.into_iter().map(|route| route.domain).collect();
            match tokio::task::spawn_blocking(move || maintain_gateway(&dev, &domains)).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => message = Some(err),
                Err(err) => message = Some(format!("同步网关失败：{err}")),
            }
        }
        *inner.last_fragment.lock().unwrap() = text;
        *inner.gateway_message.lock().unwrap() = message.clone();
    } else {
        message = inner.gateway_message.lock().unwrap().clone();
    }


    let status = build_status(&inner, message).await;
    let _ = handle.emit(EVT_GATEWAY, &status);
    status
}

/// 上次异常退出可能留下指向已关闭端口的路由：所有目标端口都不通时才清理，
/// 有端口仍在监听说明另一个启动器实例还在用这些路由，不要动它。
pub fn clear_if_stale(inner: &Arc<Inner>) {
    let Some(fragment) = fragment_path(inner) else {
        return;
    };
    let Ok(text) = fs::read_to_string(&fragment) else {
        return;
    };
    let ports = fragment_ports(&text);
    if ports.is_empty() || ports.iter().any(|port| gateway_port_open(*port)) {
        return;
    }

    if write_fragment(&fragment, FRAGMENT_HEADER).is_ok() {
        *inner.last_fragment.lock().unwrap() = FRAGMENT_HEADER.to_string();
        if let Some(dev) = dev_dir(inner) {
            let _ = reload_caddy(&dev.join("Caddyfile"));
        }
    }
}

/// 从动态路由片段里取出所有反代目标端口。
fn fragment_ports(text: &str) -> Vec<u16> {
    let mut ports = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("reverse_proxy 127.0.0.1:") else {
            continue;
        };
        if let Ok(port) = rest.trim().parse::<u16>() {
            ports.push(port);
        }
    }
    ports
}

fn gateway_port_open(port: u16) -> bool {
    let Ok(addr) = format!("127.0.0.1:{port}").parse::<SocketAddr>() else {
        return false;
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
}

/// 退出时清空动态路由，避免域名继续指向已经不存在的端口。
pub fn clear(inner: &Arc<Inner>) {
    let Some(fragment) = fragment_path(inner) else {
        return;
    };
    if write_fragment(&fragment, FRAGMENT_HEADER).is_ok() {
        *inner.last_fragment.lock().unwrap() = FRAGMENT_HEADER.to_string();
    }
}

/// 窗口关闭时同步收尾：先清空路由，再让 Caddy 重新加载，失败也不阻塞退出。
pub fn shutdown(inner: &Arc<Inner>) {
    clear(inner);
    let Some(dev) = dev_dir(inner) else {
        return;
    };
    let _ = reload_caddy(&dev.join("Caddyfile"));
}

pub async fn status(inner: Arc<Inner>) -> GatewayStatus {
    let message = inner.gateway_message.lock().unwrap().clone();
    build_status(&inner, message).await
}

async fn build_status(inner: &Arc<Inner>, message: Option<String>) -> GatewayStatus {
    let routes = collect_routes(inner);
    let fragment = fragment_path(inner);
    let dev = dev_dir(inner);
    let resolver = dev
        .as_ref()
        .map(|dir| resolver_mode(dir))
        .unwrap_or_default();

    let domains: Vec<String> = routes.iter().map(|route| route.domain.clone()).collect();
    let missing = if resolver == "coredns" {
        Vec::new()
    } else {
        tokio::task::spawn_blocking(move || missing_hosts(&domains))
            .await
            .unwrap_or_default()
    };

    let (installed, running) =
        tokio::task::spawn_blocking(caddy_service_state).await.unwrap_or((false, false));
    let admin_ready = running
        && tokio::task::spawn_blocking(caddy_admin_ready)
            .await
            .unwrap_or(false);

    GatewayStatus {
        caddy_installed: installed,
        caddy_running: running,
        admin_ready,
        resolver_mode: resolver,
        domain_suffix: suffix(&inner),
        fragment_path: fragment.map(|path| path.to_string_lossy().into_owned()),
        routes,
        missing_hosts: missing,
        message,
    }
}

fn write_fragment(path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("caddy.tmp");
    fs::write(&tmp, text.as_bytes())?;
    fs::rename(&tmp, path)
}

/// 常规同步只生成配置和热重载，系统级修改由网关面板发起。
fn maintain_gateway(dev: &Path, domains: &[String]) -> Result<(), String> {
    let caddyfile = dev.join("Caddyfile");
    if !caddyfile.is_file() {
        return Err("没有 dev/Caddyfile，本机网关不可用".to_string());
    }

    let text = fs::read_to_string(&caddyfile).map_err(|err| err.to_string())?;
    if domains.iter().any(|domain| caddyfile_defines(&text, domain)) {
        regenerate_caddyfile(dev)?;
    }

    reload_caddy(&caddyfile)
}

/// 让 dev.ps1 按当前后缀重写静态文件（Caddyfile / Corefile / 目录页）。
///
/// 只刷新文件与热更新 Caddy；CoreDNS 读的是 Corefile，改后缀后要管理员再跑一次 install。
pub fn regenerate_static(inner: &Arc<Inner>) -> Result<(), String> {
    let dev = dev_dir(inner).ok_or("还没有工作区根目录")?;
    if !dev.join("dev.ps1").is_file() {
        return Ok(());
    }
    regenerate_caddyfile(&dev)
}

/// 静态站点块会与动态路由抢同一个域名，交给 dev.ps1 重新生成一次即可让导入生效。
fn regenerate_caddyfile(dev: &Path) -> Result<(), String> {
    let script = dev.join("dev.ps1");
    if !script.is_file() {
        return Err("找不到 dev/dev.ps1，无法刷新静态路由".to_string());
    }
    let output = powershell_command()
        .arg("-File")
        .arg(&script)
        .arg("generate")
        .output()
        .map_err(|err| format!("刷新静态路由失败：{err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "刷新静态路由失败：{}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

fn caddyfile_defines(text: &str, host: &str) -> bool {
    text.lines().any(|line| {
        let trimmed = line.trim();
        let Some(rest) = trimmed
            .strip_prefix("http://")
            .or_else(|| trimmed.strip_prefix("https://"))
        else {
            return false;
        };
        let token = rest
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches('{')
            .trim();
        token.eq_ignore_ascii_case(host)
    })
}

fn caddy_service_state() -> (bool, bool) {
    let script = format!(
        "$s = Get-Service -Name '{CADDY_SERVICE}' -ErrorAction SilentlyContinue; if ($s) {{ $s.Status }} else {{ 'MISSING' }}"
    );
    match powershell(&script) {
        Ok(output) => {
            let text = String::from_utf8_lossy(&output.stdout);
            let trimmed = text.trim();
            if trimmed.eq_ignore_ascii_case("missing") || trimmed.is_empty() {
                (false, false)
            } else {
                (true, trimmed.eq_ignore_ascii_case("running"))
            }
        }
        Err(_) => (false, false),
    }
}

/// 优先走 Caddy 管理接口热重载：普通用户即可完成，不中断其它站点。
fn reload_caddy(caddyfile: &Path) -> Result<(), String> {
    let Some(caddy) = caddy_binary() else {
        return Err("找不到 caddy 可执行文件：请确认 Caddy 已安装".to_string());
    };

    let output = background::command(&caddy)
        .args([
            "reload",
            "--config",
            &caddyfile.to_string_lossy(),
            "--adapter",
            "caddyfile",
            "--address",
            "127.0.0.1:2019",
        ])
        .output()
        .map_err(|err| format!("调用 caddy reload 失败：{err}"))?;

    if output.status.success() {
        return Ok(());
    }

    if !caddy_admin_ready() {
        return Err("路由尚未生效。请在本机网关中点「应用网关配置」。".to_string());
    }
    let detail = String::from_utf8_lossy(&output.stderr);
    Err(format!("Caddy 热更新失败：{}", detail.trim()))
}

fn caddy_binary() -> Option<PathBuf> {
    if let Some(found) = find_program("caddy") {
        return Some(found);
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(program_files) = std::env::var_os("ProgramFiles") {
        candidates.push(PathBuf::from(program_files).join("Caddy").join("caddy.exe"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        candidates.push(
            local
                .join("Microsoft")
                .join("WinGet")
                .join("Links")
                .join("caddy.exe"),
        );
        let packages = local.join("Microsoft").join("WinGet").join("Packages");
        if let Ok(entries) = fs::read_dir(packages) {
            for entry in entries.flatten() {
                let exe = entry.path().join("caddy.exe");
                if exe.is_file() {
                    candidates.push(exe);
                }
            }
        }
    }
    candidates.into_iter().find(|path| path.is_file())
}

fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let extensions: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT".to_string())
            .split(';')
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty())
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&path) {
        for extension in &extensions {
            let candidate = dir.join(format!("{name}{extension}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// 管理接口只在旧配置 `admin off` 时不可用；用一次管理员重启把它打开。
fn caddy_admin_ready() -> bool {
    let Ok(addr) = "127.0.0.1:2019".parse::<SocketAddr>() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(250)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
    let request = "GET /config/ HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut buffer = [0u8; 64];
    match stream.read(&mut buffer) {
        Ok(count) if count > 0 => String::from_utf8_lossy(&buffer[..count]).contains(" 200"),
        _ => false,
    }
}

/// 一次性授权：以管理员重启 Caddy，让管理接口生效。之后热更新不再需要提权。
pub fn apply(inner: &Arc<Inner>) -> Result<String, String> {
    let dev = dev_dir(inner).ok_or("还没有工作区根目录")?;
    if dev.join("Caddyfile").is_file() {
        regenerate_caddyfile(&dev)?;
    }

    let script = format!(
        "Restart-Service -Name '{CADDY_SERVICE}' -Force -ErrorAction Stop\n"
    );
    let output = run_elevated_powershell(&script)?;
    if !output.status.success() {
        return Err("授权被取消，或管理员重启 Caddy 失败".to_string());
    }

    for _ in 0..20 {
        if caddy_admin_ready() {
            return Ok("Caddy 已重启，管理接口可用：之后域名路由会自动热更新".to_string());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err("Caddy 已重启，但管理接口仍不可用：请确认 dev/Caddyfile 里有 admin 127.0.0.1:2019".to_string())
}

pub fn install(inner: &Arc<Inner>) -> Result<String, String> {
    let dev = dev_dir(inner).ok_or("还没有工作区根目录")?;
    let script = dev.join("dev.ps1");
    if !script.is_file() {
        return Err("找不到 dev/dev.ps1，无法安装本机网关".to_string());
    }
    let quoted = script.to_string_lossy().replace('\'', "''");
    let command = format!(
        "Start-Process -FilePath 'powershell' -Verb RunAs -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','{quoted}','install'"
    );
    let output = powershell(&command)?;
    if output.status.success() {
        Ok("已发起安装：请在 UAC 窗口同意，安装完成后点「刷新网关」".to_string())
    } else {
        Err(format!(
            "发起安装失败：{}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

fn resolver_mode(dev: &Path) -> String {
    let path = dev.join(".run").join("resolver");
    fs::read_to_string(path)
        .map(|text| text.trim().to_string())
        .unwrap_or_default()
}

fn hosts_path() -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    PathBuf::from(root)
        .join("System32")
        .join("drivers")
        .join("etc")
        .join("hosts")
}

/// 只读一次 hosts，判断哪些域名还没有指向 127.0.0.1。
fn missing_hosts(domains: &[String]) -> Vec<String> {
    if domains.is_empty() {
        return Vec::new();
    }
    let text = fs::read_to_string(hosts_path()).unwrap_or_default();
    let mut known: Vec<String> = Vec::new();
    for line in text.lines() {
        let content = line.split('#').next().unwrap_or("").trim();
        if content.is_empty() {
            continue;
        }
        let mut parts = content.split_whitespace();
        let Some(ip) = parts.next() else {
            continue;
        };
        if ip != "127.0.0.1" && ip != "::1" {
            continue;
        }
        for name in parts {
            known.push(name.to_ascii_lowercase());
        }
    }
    domains
        .iter()
        .filter(|domain| !known.iter().any(|name| name == &domain.to_ascii_lowercase()))
        .cloned()
        .collect()
}

/// 只从网关面板的「写入 hosts」调用。CoreDNS 通配解析无需维护 hosts。
pub fn authorize_hosts(inner: &Arc<Inner>) -> Result<String, String> {
    let dev = dev_dir(inner).ok_or("还没有工作区根目录")?;
    if resolver_mode(&dev) == "coredns" {
        return Ok("CoreDNS 已提供域名解析".to_string());
    }
    let domains: Vec<_> = collect_routes(inner)
        .into_iter()
        .map(|route| route.domain)
        .collect();
    let missing = missing_hosts(&domains);
    if missing.is_empty() {
        return Ok("在线服务的域名已配置".to_string());
    }

    ensure_hosts(&missing, &suffix(inner))?;
    Ok(format!("已将 {} 个域名写入 hosts", missing.len()))
}

/// 写 hosts 需要管理员权限：只对缺失域名提权一次，然后读回文件核对。
fn ensure_hosts(domains: &[String], suffix: &str) -> Result<(), String> {
    if domains.is_empty() {
        return Ok(());
    }
    if !domains.iter().all(|domain| is_safe_domain(domain, suffix)) {
        return Err("域名不合法，拒绝写入 hosts".to_string());
    }

    let list = domains
        .iter()
        .map(|domain| format!("'{domain}'"))
        .collect::<Vec<_>>()
        .join(",");

    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
$hostsPath = Join-Path $env:SystemRoot 'System32\drivers\etc\hosts'
$utf8 = New-Object System.Text.UTF8Encoding $false
$text = [System.IO.File]::ReadAllText($hostsPath, $utf8)
$lines = New-Object System.Collections.Generic.List[string]
$managed = New-Object System.Collections.Generic.List[string]
$inside = $false
$known = @()
foreach ($line in ($text -split "`r?`n")) {{
    if ($line -eq '# owl-launcher begin') {{ $inside = $true; continue }}
    if ($line -eq '# owl-launcher end') {{ $inside = $false; continue }}
    if ($inside) {{ [void]$managed.Add($line) }} else {{ [void]$lines.Add($line) }}
    $content = ($line -split '#')[0].Trim()
    if (-not $content) {{ continue }}
    $parts = $content -split '\s+'
    if ($parts[0] -ne '127.0.0.1' -and $parts[0] -ne '::1') {{ continue }}
    for ($i = 1; $i -lt $parts.Count; $i++) {{ $known += $parts[$i].ToLowerInvariant() }}
}}
while ($lines.Count -gt 0 -and [string]::IsNullOrWhiteSpace($lines[$lines.Count - 1])) {{ $lines.RemoveAt($lines.Count - 1) }}
[void]$lines.Add('')
[void]$lines.Add('# owl-launcher begin')
$lines.AddRange($managed)
foreach ($name in @({list})) {{
    if ($known -notcontains $name.ToLower()) {{ [void]$lines.Add("127.0.0.1 $name") }}
}}
[void]$lines.Add('# owl-launcher end')
[System.IO.File]::WriteAllText($hostsPath, (($lines -join "`r`n") + "`r`n"), $utf8)
& ipconfig /flushdns | Out-Null
"#
    );

    let output = run_elevated_powershell(&script)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!(
            "写入 hosts 需要管理员授权（已取消或失败）{}{}",
            if stderr.is_empty() { "" } else { "：" },
            stderr
        ));
    }

    std::thread::sleep(Duration::from_millis(400));
    let still_missing = missing_hosts(domains);
    if still_missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "以下域名仍未解析：{}（可改用管理员执行 dev\\dev.cmd urls）",
            still_missing.join("、")
        ))
    }
}

fn run_elevated_powershell(script: &str) -> Result<Output, String> {
    let quoted = script.replace('\'', "''");
    let command = format!(
        "$encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes('{quoted}')); \
         $process = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -Verb RunAs \
         -WindowStyle Hidden -ArgumentList '-NoProfile','-NonInteractive','-EncodedCommand',$encoded \
         -Wait -PassThru -ErrorAction Stop; exit $process.ExitCode"
    );
    powershell(&command)
}

fn powershell_command() -> Command {
    let mut command = background::command("powershell");
    command.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass"]);
    command
}

fn powershell(script: &str) -> Result<Output, String> {
    powershell_command()
        .args(["-Command", script])
        .output()
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::GatewayRoute;

    fn route(domain: &str, port: u16) -> GatewayRoute {
        GatewayRoute {
            domain: domain.to_string(),
            port,
            app_id: "quality-manage".to_string(),
            kind: "frontend".to_string(),
        }
    }

    #[test]
    fn empty_render_is_only_header() {
        assert_eq!(render(&[]), FRAGMENT_HEADER);
    }

    #[test]
    fn render_contains_proxy_to_actual_port() {
        let text = render(&[route("quality.bitlabs.test", 8851)]);
        assert!(text.contains("http://quality.bitlabs.test {"));
        assert!(text.contains("reverse_proxy 127.0.0.1:8851"));
    }

    #[test]
    fn parses_ports_from_fragment() {
        let text = render(&[route("quality.bitlabs.test", 8851), route("quality-api.bitlabs.test", 8003)]);
        assert_eq!(fragment_ports(&text), vec![8851, 8003]);
        assert!(fragment_ports(FRAGMENT_HEADER).is_empty());
    }

    #[test]
    fn detects_static_block_for_same_host() {
        let text = "http://admin.bitlabs.test {\n\tbind 127.0.0.1\n}\n";
        assert!(caddyfile_defines(text, "admin.bitlabs.test"));
        assert!(!caddyfile_defines(text, "quality.bitlabs.test"));
    }
}
