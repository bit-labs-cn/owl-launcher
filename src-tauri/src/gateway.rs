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

pub fn dev_dir(inner: &Arc<Inner>) -> PathBuf {
    inner.dev_dir.clone()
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

fn fragment_path(inner: &Arc<Inner>) -> PathBuf {
    dev_dir(inner).join(FRAGMENT_NAME)
}

pub fn ensure_initialized(inner: &Arc<Inner>) {
    let dev = dev_dir(inner);
    if !dev.join("Caddyfile").is_file() || !dev.join("Corefile").is_file() {
        let _ = write_gateway_files(&dev, &suffix(inner), &collect_routes(inner));
    }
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
    let fragment = fragment_path(&inner);
    let dev = dev_dir(&inner);

    let mut message: Option<String> = None;
    let changed = force || text != previous;

    if changed {
        let current_suffix = suffix(&inner);
        let text_for_write = text.clone();
        let fragment_for_write = fragment.clone();
        let dev_for_write = dev.clone();
        let routes_for_index = routes.clone();
        let suffix_for_write = current_suffix.clone();
        let write_result = tokio::task::spawn_blocking(move || -> io::Result<()> {
            fs::create_dir_all(&dev_for_write)?;
            write_fragment(&fragment_for_write, &text_for_write)?;
            let www_dir = dev_for_write.join("www");
            fs::create_dir_all(&www_dir)?;
            write_index_html(&www_dir, suffix_for_write.trim_start_matches('.'), &routes_for_index)
        })
        .await;

        match write_result {
            Ok(Ok(())) => {}
            Ok(Err(err)) => message = Some(format!("写入动态路由失败：{err}")),
            Err(err) => message = Some(format!("写入动态路由失败：{err}")),
        }

        if message.is_none() {
            let dev_for_maintain = dev.clone();
            let domains: Vec<_> = routes.iter().map(|route| route.domain.clone()).collect();
            match tokio::task::spawn_blocking(move || {
                maintain_gateway(&dev_for_maintain, &current_suffix, &domains, &routes)
            })
            .await
            {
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
    let fragment = fragment_path(inner);
    let Ok(text) = fs::read_to_string(&fragment) else {
        return;
    };
    let ports = fragment_ports(&text);
    if ports.is_empty() || ports.iter().any(|port| gateway_port_open(*port)) {
        return;
    }

    if write_fragment(&fragment, FRAGMENT_HEADER).is_ok() {
        *inner.last_fragment.lock().unwrap() = FRAGMENT_HEADER.to_string();
        let dev = dev_dir(inner);
        let _ = reload_caddy(&dev.join("Caddyfile"));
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
    let fragment = fragment_path(inner);
    if write_fragment(&fragment, FRAGMENT_HEADER).is_ok() {
        *inner.last_fragment.lock().unwrap() = FRAGMENT_HEADER.to_string();
    }
}

/// 窗口关闭时同步收尾：先清空路由，再让 Caddy 重新加载，失败也不阻塞退出。
pub fn shutdown(inner: &Arc<Inner>) {
    clear(inner);
    let dev = dev_dir(inner);
    let _ = reload_caddy(&dev.join("Caddyfile"));
}

pub async fn status(inner: Arc<Inner>) -> GatewayStatus {
    let message = inner.gateway_message.lock().unwrap().clone();
    build_status(&inner, message).await
}

async fn build_status(inner: &Arc<Inner>, mut message: Option<String>) -> GatewayStatus {
    let routes = collect_routes(inner);
    let fragment = fragment_path(inner);
    let dev = dev_dir(inner);
    let resolver = resolver_mode(&dev);

    let domains: Vec<String> = routes.iter().map(|route| route.domain.clone()).collect();
    let missing = if resolver == "coredns" {
        Vec::new()
    } else {
        tokio::task::spawn_blocking(move || missing_hosts(&domains))
            .await
            .unwrap_or_default()
    };

    let caddyfile = dev.join("Caddyfile");
    let (installed, running, config_matches) =
        tokio::task::spawn_blocking(move || caddy_service_state(&caddyfile))
            .await
            .unwrap_or((false, false, true));
    let admin_ready = running
        && config_matches
        && tokio::task::spawn_blocking(caddy_admin_ready)
            .await
            .unwrap_or(false);
    if installed && !config_matches && message.is_none() {
        message = Some(
            "本机 Caddy 服务仍指向旧目录，请点「应用网关配置」更新服务路径".to_string(),
        );
    }

    GatewayStatus {
        caddy_installed: installed,
        caddy_running: running,
        admin_ready,
        resolver_mode: resolver,
        domain_suffix: suffix(inner),
        fragment_path: Some(fragment.to_string_lossy().into_owned()),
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
fn maintain_gateway(
    dev: &Path,
    suffix: &str,
    domains: &[String],
    routes: &[GatewayRoute],
) -> Result<(), String> {
    let caddyfile = dev.join("Caddyfile");
    if !caddyfile.is_file() {
        write_gateway_files(dev, suffix, routes)?;
    }

    let text = fs::read_to_string(&caddyfile).map_err(|err| err.to_string())?;
    if domains.iter().any(|domain| caddyfile_defines(&text, domain)) {
        write_gateway_files(dev, suffix, routes)?;
    }

    reload_caddy(&caddyfile)
}

/// 按当前后缀重写静态文件（Caddyfile / Corefile / 目录页）。
///
/// 只刷新文件与热更新 Caddy；CoreDNS 读的是 Corefile，改后缀后要通过「应用网关配置」或「安装网关」生效。
pub fn regenerate_static(inner: &Arc<Inner>) -> Result<(), String> {
    let dev = dev_dir(inner);
    write_gateway_files(&dev, &suffix(inner), &collect_routes(inner))
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn write_index_html(www_dir: &Path, domain: &str, routes: &[GatewayRoute]) -> io::Result<()> {
    let mut rows = String::new();
    if routes.is_empty() {
        rows.push_str(
            "<tr><td colspan=\"3\">还没有应用在运行：在 owl-launcher 点「启动」后会自动挂载到这里。</td></tr>\n",
        );
    } else {
        for route in routes {
            let host = escape_html(&route.domain);
            rows.push_str(&format!(
                "<tr><td><a href=\"http://{host}\">{host}</a></td><td>{}</td><td>在听</td></tr>\n",
                route.port
            ));
        }
    }

    let safe_domain = escape_html(domain);
    let html = format!(
        "<!DOCTYPE html>\n\
<html lang=\"zh-CN\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <title>{safe_domain}</title>\n\
  <style>\n\
    body {{ font-family: \"Segoe UI\", sans-serif; margin: 2rem auto; max-width: 60rem; color: #1c1917; background: #fafaf9; }}\n\
    h1 {{ font-size: 1.4rem; }}\n\
    p {{ color: #57534e; }}\n\
    table {{ width: 100%; border-collapse: collapse; background: #fff; }}\n\
    th, td {{ text-align: left; padding: 0.45rem 0.6rem; border-bottom: 1px solid #e7e5e4; }}\n\
    th {{ font-size: 0.85rem; color: #78716c; }}\n\
    a {{ color: #0f766e; }}\n\
  </style>\n\
</head>\n\
<body>\n\
  <h1>{safe_domain}</h1>\n\
  <p>本机调试入口，域名由 owl-launcher 自动挂载。</p>\n\
  <table>\n\
    <thead><tr><th>域名</th><th>端口</th><th>状态</th></tr></thead>\n\
    <tbody>\n\
{rows}    </tbody>\n\
  </table>\n\
</body>\n\
</html>\n"
    );
    fs::write(www_dir.join("index.html"), html.as_bytes())
}

pub fn write_gateway_files(
    dev: &Path,
    suffix: &str,
    routes: &[GatewayRoute],
) -> Result<(), String> {
    fs::create_dir_all(dev).map_err(|err| format!("创建 dev 目录失败：{err}"))?;
    let www_dir = dev.join("www");
    fs::create_dir_all(&www_dir).map_err(|err| format!("创建 www 目录失败：{err}"))?;

    let fragment = dev.join(FRAGMENT_NAME);
    if !fragment.is_file() {
        write_fragment(&fragment, FRAGMENT_HEADER)
            .map_err(|err| format!("写入路由片段失败：{err}"))?;
    }

    let domain = suffix.trim_start_matches('.');
    let www_slash = www_dir.to_string_lossy().replace('\\', "/");
    let fragment_slash = fragment.to_string_lossy().replace('\\', "/");
    let caddy = format!(
        "{{\n\t# 只监听本机，供 owl-launcher 用 caddy reload 热更新路由，不用管理员重启服务\n\tadmin 127.0.0.1:2019\n\tauto_https off\n\tpersist_config off\n}}\n\n\
http://{domain} {{\n\tbind 127.0.0.1\n\troot * {www_slash}\n\tfile_server\n\tencode gzip\n}}\n\
# owl-launcher 动态路由：由启动器写入，不要手改\n\
import \"{fragment_slash}\"\n\
http://*.{domain} {{\n\tbind 127.0.0.1\n\troot * {www_slash}\n\tfile_server\n}}\n"
    );
    fs::write(dev.join("Caddyfile"), caddy.as_bytes())
        .map_err(|err| format!("写入 Caddyfile 失败：{err}"))?;

    let core = format!(
        "{suffix}:53 {{\n    bind 127.0.0.1\n    template IN A {{\n        answer \"{{{{ .Name }}}} 60 IN A 127.0.0.1\"\n    }}\n}}\n"
    );
    fs::write(dev.join("Corefile"), core.as_bytes())
        .map_err(|err| format!("写入 Corefile 失败：{err}"))?;

    write_index_html(&www_dir, domain, routes)
        .map_err(|err| format!("写入目录页失败：{err}"))?;
    Ok(())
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

fn caddy_service_state(expected_caddyfile: &Path) -> (bool, bool, bool) {
    let script = format!(
        "$s = Get-Service -Name '{CADDY_SERVICE}' -ErrorAction SilentlyContinue; \
         if (-not $s) {{ 'MISSING' }} else {{ \
           $w = Get-CimInstance Win32_Service -Filter \"Name='{CADDY_SERVICE}'\" -ErrorAction SilentlyContinue; \
           \"$($s.Status)|$($w.PathName)\" \
         }}"
    );
    match powershell(&script) {
        Ok(output) => {
            let text = String::from_utf8_lossy(&output.stdout);
            let trimmed = text.trim();
            if trimmed.eq_ignore_ascii_case("missing") || trimmed.is_empty() {
                (false, false, true)
            } else {
                let (status, path_name) = trimmed.split_once('|').unwrap_or((trimmed, ""));
                let running = status.trim().eq_ignore_ascii_case("running");
                let expected = expected_caddyfile
                    .to_string_lossy()
                    .replace('/', "\\")
                    .to_ascii_lowercase();
                let actual = path_name.replace('/', "\\").to_ascii_lowercase();
                let matches = actual.is_empty() || actual.contains(&expected);
                (true, running, matches)
            }
        }
        Err(_) => (false, false, true),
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

/// 一次性授权：以管理员更新服务路径（含 dev 目录迁移场景）并重启 Caddy，让管理接口生效。
pub fn apply(inner: &Arc<Inner>) -> Result<String, String> {
    let dev = dev_dir(inner);
    write_gateway_files(&dev, &suffix(inner), &collect_routes(inner))?;

    let caddyfile = dev.join("Caddyfile");
    let corefile = dev.join("Corefile");
    let coredns = dev.join("bin").join("coredns.exe");

    let mut script_lines = Vec::new();
    if let Some(caddy) = caddy_binary() {
        let bin = format!(
            "\"{}\" run --config \"{}\" --adapter caddyfile",
            caddy.display(),
            caddyfile.display()
        );
        let escaped = bin.replace('\'', "''");
        script_lines.push(format!("& sc.exe config '{CADDY_SERVICE}' binPath= '{escaped}' | Out-Null"));
    }
    if coredns.is_file() && corefile.is_file() {
        let dns_bin = format!(
            "\"{}\" -windows-service -conf \"{}\"",
            coredns.display(),
            corefile.display()
        );
        let escaped = dns_bin.replace('\'', "''");
        script_lines.push(format!(
            "if (Get-Service -Name 'bitlabs-dns' -ErrorAction SilentlyContinue) {{ & sc.exe config 'bitlabs-dns' binPath= '{escaped}' | Out-Null }}"
        ));
    }
    script_lines.push(format!(
        "Restart-Service -Name '{CADDY_SERVICE}' -Force -ErrorAction Stop"
    ));

    let script = script_lines.join("\n") + "\n";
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
    let dev = dev_dir(inner);
    let current_suffix = suffix(inner);
    let routes = collect_routes(inner);
    write_gateway_files(&dev, &current_suffix, &routes)?;

    let domain = current_suffix.trim_start_matches('.');
    let caddyfile = dev.join("Caddyfile");
    let corefile = dev.join("Corefile");
    let run_dir = dev.join(".run");
    let bin_dir = dev.join("bin");
    let mut host_names = vec![domain.to_string()];
    for route in &routes {
        if !host_names.iter().any(|item| item == &route.domain) {
            host_names.push(route.domain.clone());
        }
    }
    let hosts_array = host_names
        .iter()
        .map(|name| format!("'{}'", name.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(",");

    let esc = |p: &Path| p.to_string_lossy().replace('\'', "''");
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
$CaddyfilePath = '{caddyfile}'
$CorefilePath = '{corefile}'
$RunDir = '{run_dir}'
$BinDir = '{bin_dir}'
$Domain = '{domain}'
$DomainSuffix = '{suffix}'
$DnsService = 'bitlabs-dns'
$CaddyService = '{caddy_service}'

$regPath = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings'
$settings = Get-ItemProperty -Path $regPath -ErrorAction SilentlyContinue
if ($settings -and $settings.ProxyEnable -eq 1) {{
    $current = [string]$settings.ProxyOverride
    $needed = @($Domain, "*.$Domain")
    $missing = @($needed | Where-Object {{ $current -notmatch [regex]::Escape($_) }})
    if ($missing.Count -gt 0) {{
        $updated = $current.Trim().TrimEnd(';')
        if ($updated) {{ $updated += ';' }}
        $updated += ($missing -join ';')
        Set-ItemProperty -Path $regPath -Name ProxyOverride -Value $updated
    }}
}}

function Find-Caddy {{
    $cmd = Get-Command caddy.exe -ErrorAction SilentlyContinue
    if ($cmd) {{ return $cmd.Source }}
    foreach ($candidate in @(
        (Join-Path $env:ProgramFiles 'Caddy\caddy.exe'),
        (Join-Path $env:LocalAppData 'Microsoft\WinGet\Links\caddy.exe')
    )) {{
        if (Test-Path $candidate) {{ return $candidate }}
    }}
    $found = Get-ChildItem -Path (Join-Path $env:LocalAppData 'Microsoft\WinGet\Packages') -Filter caddy.exe -Recurse -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($found) {{ return $found.FullName }}
    return $null
}}

$caddy = Find-Caddy
if (-not $caddy) {{
    winget install --id CaddyServer.Caddy -e --accept-package-agreements --accept-source-agreements --disable-interactivity
    $caddy = Find-Caddy
    if (-not $caddy) {{ throw 'Caddy 安装后仍找不到 caddy.exe' }}
}}

$coredns = Join-Path $BinDir 'coredns.exe'
if (-not (Test-Path $coredns)) {{
    if (-not (Test-Path $BinDir)) {{ New-Item -ItemType Directory -Path $BinDir | Out-Null }}
    $release = Invoke-RestMethod -Uri 'https://api.github.com/repos/coredns/coredns/releases/latest' -Headers @{{ 'User-Agent' = 'bitlabs-dev' }}
    $asset = $release.assets | Where-Object {{ $_.name -like '*windows_amd64.tgz' }} | Select-Object -First 1
    if (-not $asset) {{ throw '找不到 CoreDNS 的 Windows 压缩包' }}
    $tarball = Join-Path $BinDir $asset.name
    Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $tarball
    tar -xzf $tarball -C $BinDir
    Remove-Item $tarball
    if (-not (Test-Path $coredns)) {{ throw '解压后没有 coredns.exe' }}
}}

function Install-GatewayService($Name, $Display, $BinaryPath) {{
    if (Get-Service -Name $Name -ErrorAction SilentlyContinue) {{
        & sc.exe config $Name start= auto binPath= $BinaryPath | Out-Null
    }} else {{
        New-Service -Name $Name -BinaryPathName $BinaryPath -DisplayName $Display -StartupType Automatic | Out-Null
    }}
    $shown = & sc.exe sdshow $Name
    $sddl = @($shown | Where-Object {{ $_ -match '^D:' }} | Select-Object -Last 1)
    if ($sddl) {{
        $sddl = $sddl.Trim()
        if ($sddl -notmatch '\(A;;[^)]*RPWP') {{
            if ($sddl -match 'S:') {{ $sddl = $sddl -replace 'S:', '(A;;RPWPLC;;;AU)S:' }} else {{ $sddl = $sddl + '(A;;RPWPLC;;;AU)' }}
            & sc.exe sdset $Name $sddl | Out-Null
        }}
    }}
}}

$caddyBin = '"{{0}}" run --config "{{1}}" --adapter caddyfile' -f $caddy, $CaddyfilePath
$dnsBin = '"{{0}}" -windows-service -conf "{{1}}"' -f $coredns, $CorefilePath
Install-GatewayService $CaddyService 'BitLabs Caddy' $caddyBin
Install-GatewayService $DnsService 'BitLabs DNS' $dnsBin
Restart-Service -Name $CaddyService -Force

$blockers = @(Get-NetUDPEndpoint -LocalPort 53 -ErrorAction SilentlyContinue | Where-Object {{
    $addr = [string]$_.LocalAddress
    if ($addr -ne '0.0.0.0' -and $addr -ne '127.0.0.1' -and $addr -ne '::' -and $addr -ne '::1') {{ return $false }}
    $proc = Get-Process -Id $_.OwningProcess -ErrorAction SilentlyContinue
    -not ($proc -and $proc.ProcessName -eq 'coredns')
}})

if (-not (Test-Path $RunDir)) {{ New-Item -ItemType Directory -Path $RunDir | Out-Null }}
$utf8 = New-Object System.Text.UTF8Encoding $false
$hostsPath = Join-Path $env:SystemRoot 'System32\drivers\etc\hosts'

if ($blockers.Count -gt 0) {{
    & sc.exe config $DnsService start= demand | Out-Null
    Stop-Service -Name $DnsService -Force -ErrorAction SilentlyContinue
    $targets = @($DomainSuffix, '.bitlabs.test') | Select-Object -Unique
    foreach ($rule in @(Get-DnsClientNrptRule -ErrorAction SilentlyContinue | Where-Object {{ $targets -contains $_.Namespace }})) {{
        Remove-DnsClientNrptRule -Name $rule.Name -Force
    }}
    $text = [System.IO.File]::ReadAllText($hostsPath, $utf8).TrimStart([char]0xFEFF)
    $lines = New-Object System.Collections.Generic.List[string]
    $skip = $false
    foreach ($line in ($text -split "`r?`n")) {{
        if ($line -eq '# bitlabs-dev begin') {{ $skip = $true; continue }}
        if ($line -eq '# bitlabs-dev end') {{ $skip = $false; continue }}
        if (-not $skip) {{ [void]$lines.Add($line) }}
    }}
    while ($lines.Count -gt 0 -and [string]::IsNullOrWhiteSpace($lines[$lines.Count - 1])) {{ $lines.RemoveAt($lines.Count - 1) }}
    [void]$lines.Add('')
    [void]$lines.Add('# bitlabs-dev begin')
    foreach ($name in @({hosts_array})) {{ [void]$lines.Add("127.0.0.1 $name") }}
    [void]$lines.Add('# bitlabs-dev end')
    [System.IO.File]::WriteAllText($hostsPath, (($lines -join "`r`n") + "`r`n"), $utf8)
    Clear-DnsClientCache
    [System.IO.File]::WriteAllText((Join-Path $RunDir 'resolver'), 'hosts', $utf8)
}} else {{
    $rule = Get-DnsClientNrptRule -ErrorAction SilentlyContinue | Where-Object {{ $_.Namespace -eq $DomainSuffix }}
    if (-not $rule) {{
        Add-DnsClientNrptRule -Namespace $DomainSuffix -NameServers '127.0.0.1' -Comment 'bitlabs local dev' | Out-Null
    }}
    & sc.exe config $DnsService start= auto | Out-Null
    $text = [System.IO.File]::ReadAllText($hostsPath, $utf8)
    if ($text -match '# bitlabs-dev begin') {{
        $lines = New-Object System.Collections.Generic.List[string]
        $skip = $false
        foreach ($line in ($text -split "`r?`n")) {{
            if ($line -eq '# bitlabs-dev begin') {{ $skip = $true; continue }}
            if ($line -eq '# bitlabs-dev end') {{ $skip = $false; continue }}
            if (-not $skip) {{ [void]$lines.Add($line) }}
        }}
        [System.IO.File]::WriteAllText($hostsPath, (($lines -join "`r`n").TrimEnd() + "`r`n"), $utf8)
        Clear-DnsClientCache
    }}
    Restart-Service -Name $DnsService -Force -ErrorAction Stop
    [System.IO.File]::WriteAllText((Join-Path $RunDir 'resolver'), 'coredns', $utf8)
}}
"#,
        caddyfile = esc(&caddyfile),
        corefile = esc(&corefile),
        run_dir = esc(&run_dir),
        bin_dir = esc(&bin_dir),
        domain = domain.replace('\'', "''"),
        suffix = current_suffix.replace('\'', "''"),
        caddy_service = CADDY_SERVICE,
        hosts_array = hosts_array,
    );

    let output = run_elevated_powershell(&script)?;
    if output.status.success() {
        Ok("本机网关已安装并完成配置".to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(format!(
            "安装本机网关失败（可能已取消管理员授权）{}{}",
            if stderr.is_empty() { "" } else { "：" },
            stderr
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
    let dev = dev_dir(inner);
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
            "以下域名仍未解析：{}（请点「写入 hosts」重试或检查系统 hosts 文件）",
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

    #[test]
    fn writes_gateway_static_files_without_scripts() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("gateway-files-test")
            .join(std::process::id().to_string());
        fs::remove_dir_all(&dir).ok();

        write_gateway_files(&dir, ".dev.bit-labs.cn", &[route("quality.dev.bit-labs.cn", 8851)]).unwrap();

        let caddyfile = fs::read_to_string(dir.join("Caddyfile")).unwrap();
        assert!(caddyfile.contains("admin 127.0.0.1:2019"));
        assert!(caddyfile.contains("http://dev.bit-labs.cn {"));
        assert!(caddyfile.contains("owl-launcher.caddy"));

        let corefile = fs::read_to_string(dir.join("Corefile")).unwrap();
        assert!(corefile.contains(".dev.bit-labs.cn:53 {"));

        let index = fs::read_to_string(dir.join("www").join("index.html")).unwrap();
        assert!(index.contains("quality.dev.bit-labs.cn"));
        assert!(index.contains("8851"));

        fs::remove_dir_all(&dir).ok();
    }
}
