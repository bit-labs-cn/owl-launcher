use crate::background;
use crate::models::{
    LogLine, OwlApp, ProcState, ProcStatus, TargetLaunch, TargetOverrides,
};
use crate::state::{Inner, LOG_LIMIT};
use regex::Regex;
use serde::Serialize;
use std::collections::HashMap;
use std::fs;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Runtime};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

pub const EVT_STATUS: &str = "proc-status";
pub const EVT_LOG: &str = "proc-log";
pub const EVT_GATEWAY: &str = "gateway-status";

/// 后端编译 + 首次迁移可能比较慢，给足时间再判定失败。
const BACKEND_READY_TIMEOUT: Duration = Duration::from_secs(180);
/// 前端首次可能需要 pnpm install，等待更久。
const FRONTEND_READY_TIMEOUT: Duration = Duration::from_secs(300);
/// 等 dev server 自己打印地址的宽限期；超过后按配置里的提示端口兜底探测。
const HINT_FALLBACK_DELAY: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_millis(250);

pub fn backend_key(app_id: &str) -> String {
    format!("{app_id}::backend")
}

pub fn frontend_key(app_id: &str, front_key: &str) -> String {
    format!("{app_id}::front::{front_key}")
}

pub fn runtime_key(workspace_id: &str, target_key: &str) -> String {
    format!("{workspace_id}::{target_key}")
}

pub fn split_runtime_key(key: &str) -> Option<(&str, &str)> {
    key.split_once("::")
}

#[derive(Clone, Debug)]
pub enum Target {
    Backend { port: Option<u16> },
    /// `port_hint` 来自前端 `.env` 的 `VITE_PORT`，或站点 dev 脚本/框架配置。启动前先结束占用这个端口的进程。
    Frontend {
        port_hint: u16,
        /// 用户端站点跟随的后端地址；以环境变量注入，站点不再依赖写死的默认端口。
        api_origin: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub struct StartSpec {
    pub key: String,
    pub workspace_id: String,
    pub target_key: String,
    pub app_id: String,
    pub kind: String,
    pub label: String,
    pub cwd: PathBuf,
    pub domain: Option<String>,
    pub target: Target,
    /// 用户在「启动配置」里覆盖的命令、参数与环境变量；默认值时按标准方式启动。
    pub overrides: TargetOverrides,
}

/// 最终要执行的程序与参数，由默认启动方式或用户覆盖解析而来。
#[derive(Clone, Debug)]
struct Invocation {
    program: String,
    args: Vec<String>,
}

#[derive(Clone, Serialize)]
struct LogPayload {
    key: String,
    line: LogLine,
}

/// 一个应用的全部启动入口：后端在前，各前端按扫描顺序随后。
///
/// 整应用启动和界面上的单入口启动共用这份定义，保证入口 key、端口与域名一致。
/// `overrides` 是工作区配置里按 `target_key` 保存的启动覆盖，缺省即为默认启动方式。
pub fn app_specs(
    workspace_id: &str,
    app: &OwlApp,
    overrides: &HashMap<String, TargetOverrides>,
) -> Vec<StartSpec> {
    let backend_target = backend_key(&app.id);
    let mut specs = vec![StartSpec {
        key: runtime_key(workspace_id, &backend_target),
        workspace_id: workspace_id.to_string(),
        target_key: backend_target,
        app_id: app.id.clone(),
        kind: "backend".to_string(),
        label: format!("{} · 后端", app.title),
        cwd: PathBuf::from(&app.dir),
        domain: Some(app.backend_domain.clone()).filter(|value| !value.is_empty()),
        target: Target::Backend {
            port: app.backend_port,
        },
        overrides: TargetOverrides::default(),
    }];

    for front in &app.fronts {
        // 用户端站点的代理目标由启动器按跟随的应用注入，避免站点配置里的端口过期。
        let api_origin = front
            .external
            .then(|| app.backend_port)
            .flatten()
            .map(|port| format!("http://127.0.0.1:{port}"));
        let target_key = frontend_key(&app.id, &front.key);
        specs.push(StartSpec {
            key: runtime_key(workspace_id, &target_key),
            workspace_id: workspace_id.to_string(),
            target_key,
            app_id: app.id.clone(),
            kind: "frontend".to_string(),
            label: format!("{} · {}", app.title, front.role),
            cwd: PathBuf::from(&front.dir),
            domain: Some(front.domain.clone()).filter(|value| !value.is_empty()),
            target: Target::Frontend {
                port_hint: front.port_hint,
                api_origin,
            },
            overrides: TargetOverrides::default(),
        });
    }

    for spec in &mut specs {
        if let Some(saved) = overrides.get(&spec.target_key) {
            spec.overrides = saved.clone();
        }
    }

    specs
}

/// 启动一个应用的后端与全部前端。已在运行的入口自动跳过。
pub async fn start_app<RT: Runtime>(
    inner: Arc<Inner>,
    handle: AppHandle<RT>,
    workspace_id: String,
    app: OwlApp,
) {
    let overrides = {
        let cfg = inner.cfg.lock().unwrap();
        cfg.get_workspace(&workspace_id)
            .map(|ws| ws.targets.clone())
            .unwrap_or_default()
    };
    for spec in app_specs(&workspace_id, &app, &overrides) {
        start_target(inner.clone(), handle.clone(), spec).await;
    }
}

pub async fn start_target<RT: Runtime>(
    inner: Arc<Inner>,
    handle: AppHandle<RT>,
    spec: StartSpec,
) {
    if inner.shutting_down.load(Ordering::SeqCst) {
        return;
    }

    let generation = inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
    let previous_port = {
        let procs = inner.procs.lock().unwrap();
        match procs.get(&spec.key) {
            // 本启动器已经拉起的入口不重复启动，也不把自己杀掉。
            Some(existing)
                if matches!(existing.status.state, ProcState::Starting | ProcState::Running)
                    && existing.status.pid.is_some() =>
            {
                return;
            }
            Some(existing) => existing.status.port,
            None => None,
        }
    };

    {
        let mut procs = inner.procs.lock().unwrap();
        procs.insert(
            spec.key.clone(),
            crate::state::ManagedProc {
                status: ProcStatus {
                    key: spec.key.clone(),
                    workspace_id: spec.workspace_id.clone(),
                    target_key: spec.target_key.clone(),
                    app_id: spec.app_id.clone(),
                    kind: spec.kind.clone(),
                    label: spec.label.clone(),
                    state: ProcState::Starting,
                    state_text: ProcState::Starting.label().to_string(),
                    port: None,
                    domain: spec.domain.clone(),
                    detail: "准备启动".to_string(),
                    pid: None,
                    started_at: Some(now_millis()),
                },
                generation,
            },
        );
    }
    emit_current(&inner, &handle, &spec.key);

    match spec.target.clone() {
        Target::Backend { port } => {
            // 命令被覆盖后，端口不再由 router.yaml 决定：等进程自己打印地址，或按配置端口探测。
            let overridden = spec.overrides.command.is_some();
            if port.is_none() && !overridden {
                set_state(
                    &inner,
                    &handle,
                    &spec.key,
                    generation,
                    ProcState::Failed,
                    "conf/router.yaml 里没有 server.port，先启动一次后端让框架生成配置，再重新扫描",
                );
                crate::gateway::request_sync(inner.clone(), handle.clone());
                return;
            }

            let mut ports: Vec<u16> = port.into_iter().collect();
            if let Some(previous) = previous_port {
                if !ports.contains(&previous) {
                    ports.push(previous);
                }
            }
            if !reclaim_ports(&ports).await {
                let occupied = ports
                    .iter()
                    .find(|port| port_open(**port))
                    .copied()
                    .unwrap_or_default();
                set_state(
                    &inner,
                    &handle,
                    &spec.key,
                    generation,
                    ProcState::Failed,
                    &format!("端口 {occupied} 上的进程没有退出，启动已取消"),
                );
                return;
            }

            let invocation = match resolve_invocation(&spec) {
                Ok(invocation) => invocation,
                Err(message) => {
                    set_state(
                        &inner,
                        &handle,
                        &spec.key,
                        generation,
                        ProcState::Failed,
                        &message,
                    );
                    return;
                }
            };
            let mut command = Command::from(background::command(&invocation.program));
            command.args(&invocation.args);
            apply_env(&mut command, &spec.overrides);

            spawn_process(
                inner.clone(),
                handle.clone(),
                &spec.key,
                generation,
                command,
                &spec.cwd,
                if overridden { None } else { port },
                overridden,
                BACKEND_READY_TIMEOUT,
            )
            .await;

            if let (true, Some(hint)) = (overridden, port) {
                spawn_hint_fallback(
                    inner.clone(),
                    handle.clone(),
                    spec.key.clone(),
                    generation,
                    hint,
                    BACKEND_READY_TIMEOUT,
                );
            }
        }
        Target::Frontend {
            port_hint,
            api_origin,
        } => {
            let mut ports = vec![port_hint];
            if let Some(port) = previous_port {
                if port != port_hint {
                    ports.push(port);
                }
            }
            if !reclaim_ports(&ports).await {
                let occupied = ports
                    .iter()
                    .find(|port| port_open(**port))
                    .copied()
                    .unwrap_or(port_hint);
                set_state(
                    &inner,
                    &handle,
                    &spec.key,
                    generation,
                    ProcState::Failed,
                    &format!("端口 {occupied} 上的进程没有退出，启动已取消"),
                );
                return;
            }

            let invocation = match resolve_invocation(&spec) {
                Ok(invocation) => invocation,
                Err(message) => {
                    set_state(
                        &inner,
                        &handle,
                        &spec.key,
                        generation,
                        ProcState::Failed,
                        &message,
                    );
                    return;
                }
            };
            let mut command = Command::from(background::command(&invocation.program));
            command.args(&invocation.args);
            if let Some(origin) = api_origin {
                // 站点用 `process.env.NUXT_API_ORIGIN || 默认值`，注入后以实际后端为准。
                command.env("NUXT_API_ORIGIN", &origin);
            }
            // 用户设置的环境变量放在最后，站点示例里的默认值可以被显式覆盖。
            apply_env(&mut command, &spec.overrides);

            spawn_process(
                inner.clone(),
                handle.clone(),
                &spec.key,
                generation,
                command,
                &spec.cwd,
                None,
                true,
                FRONTEND_READY_TIMEOUT,
            )
            .await;
            spawn_hint_fallback(
                inner.clone(),
                handle.clone(),
                spec.key.clone(),
                generation,
                port_hint,
                FRONTEND_READY_TIMEOUT,
            );
        }
    }
}

/// 默认启动方式：后端 `go run .`，前端 `pnpm dev`。
pub fn default_invocation_parts(spec: &StartSpec) -> (String, Vec<String>) {
    match spec.target {
        Target::Backend { .. } => ("go".to_string(), vec!["run".to_string(), ".".to_string()]),
        Target::Frontend { .. } => ("pnpm".to_string(), vec!["dev".to_string()]),
    }
}

/// 描述一个入口当前的启动方式：界面用它回显命令与参数，并作为「恢复默认」的目标值。
pub fn describe_target(spec: &StartSpec) -> TargetLaunch {
    let (default_command, default_args) = default_invocation_parts(spec);
    let custom = !spec.overrides.is_default();

    // 只填了环境变量时命令与参数仍是默认值，不要因为覆盖存在就当成空参数。
    let (command, args) = match (&spec.overrides.command, custom) {
        (Some(command), true) => (command.clone(), spec.overrides.args.clone()),
        _ => (default_command.clone(), default_args.clone()),
    };

    let (resolved, ready) = match resolve_invocation(spec) {
        Ok(invocation) => (command_line(&invocation), true),
        Err(message) => (message, false),
    };

    TargetLaunch {
        key: spec.key.clone(),
        target_key: spec.target_key.clone(),
        command,
        args,
        env: spec.overrides.env.clone(),
        default_command,
        default_args,
        resolved,
        ready,
        custom,
    }
}

/// 拼成给人看的命令行：含空格的参数加引号，避免看不出参数边界。
fn command_line(invocation: &Invocation) -> String {
    let mut parts = vec![quote_if_needed(&invocation.program)];
    parts.extend(invocation.args.iter().map(|arg| quote_if_needed(arg)));
    parts.join(" ")
}

fn quote_if_needed(value: &str) -> String {
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        format!("\"{value}\"")
    } else {
        value.to_string()
    }
}

/// 默认启动方式：后端 `go run .`，前端 `pnpm dev`。
fn resolve_invocation(spec: &StartSpec) -> Result<Invocation, String> {
    if let Some(program) = spec
        .overrides
        .command
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Ok(wrap_script(program, spec.overrides.args.clone()));
    }

    match spec.target {
        Target::Backend { .. } => {
            let go = resolve_go().ok_or_else(|| {
                "找不到 go 可执行文件：请把 Go 加入 PATH，或在「启动配置」里指定命令".to_string()
            })?;
            Ok(Invocation {
                program: go.to_string_lossy().into_owned(),
                args: vec!["run".to_string(), ".".to_string()],
            })
        }
        Target::Frontend { .. } => {
            let (program, args) = resolve_frontend_command().ok_or_else(|| {
                "找不到 pnpm：请先安装 Node.js 与 pnpm，或在「启动配置」里指定命令".to_string()
            })?;
            Ok(Invocation { program, args })
        }
    }
}

/// Windows 下 `.cmd` / `.bat` 不能直接创建进程，统一经 `cmd /C` 拉起。
fn wrap_script(program: &str, args: Vec<String>) -> Invocation {
    #[cfg(windows)]
    {
        let lower = program.to_ascii_lowercase();
        if lower.ends_with(".cmd") || lower.ends_with(".bat") {
            let mut wrapped = vec!["/C".to_string(), program.to_string()];
            wrapped.extend(args);
            return Invocation {
                program: "cmd".to_string(),
                args: wrapped,
            };
        }
    }
    Invocation {
        program: program.to_string(),
        args,
    }
}

fn apply_env(command: &mut Command, overrides: &TargetOverrides) {
    for (name, value) in &overrides.env {
        command.env(name, value);
    }
}

#[allow(clippy::too_many_arguments)]
async fn spawn_process<RT: Runtime>(
    inner: Arc<Inner>,
    handle: AppHandle<RT>,
    key: &str,
    generation: u64,
    mut command: Command,
    cwd: &Path,
    known_port: Option<u16>,
    detect_port: bool,
    ready_timeout: Duration,
) {
    command
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            let detail = format!("启动失败：{err}");
            set_state(
                &inner,
                &handle,
                key,
                generation,
                ProcState::Failed,
                &detail,
            );
            return;
        }
    };

    let pid = child.id();
    let detail = match known_port {
        Some(port) => format!("进程已拉起（pid {pid:?}），等待端口 {port} 就绪"),
        None => format!("进程已拉起（pid {pid:?}），等待 dev server 输出端口"),
    };
    update_status(&inner, &handle, key, generation, |status| {
        status.pid = pid;
        status.port = known_port;
        status.detail = detail.clone();
    });

    if let Some(stdout) = child.stdout.take() {
        pump(
            inner.clone(),
            handle.clone(),
            key.to_string(),
            generation,
            "stdout",
            stdout,
            detect_port,
        );
    }
    if let Some(stderr) = child.stderr.take() {
        pump(
            inner.clone(),
            handle.clone(),
            key.to_string(),
            generation,
            "stderr",
            stderr,
            detect_port,
        );
    }

    let key_owned = key.to_string();
    let wait_inner = inner.clone();
    let wait_handle = handle.clone();
    tauri::async_runtime::spawn(async move {
        let code = match child.wait().await {
            Ok(status) => status.code(),
            Err(_) => None,
        };
        // 重启会复用同一个 key：旧进程的退出回调只能处理自己那一代，否则会覆盖新一轮的状态。
        let current = {
            let procs = wait_inner.procs.lock().unwrap();
            procs
                .get(&key_owned)
                .filter(|entry| entry.generation == generation)
                .map(|entry| entry.status.state)
        };
        match current {
            Some(state) if state.is_live() => {
                let detail = match code {
                    Some(0) => "进程已退出".to_string(),
                    Some(code) => format!("进程退出，退出码 {code}"),
                    None => "进程被终止".to_string(),
                };
                let next = if state == ProcState::Starting || code.unwrap_or(1) != 0 {
                    ProcState::Failed
                } else {
                    ProcState::Stopped
                };
                update_status(&wait_inner, &wait_handle, &key_owned, generation, |status| {
                    status.state = next;
                    status.pid = None;
                    status.port = None;
                    status.detail = detail.clone();
                });
                crate::gateway::request_sync(wait_inner.clone(), wait_handle.clone());
            }
            _ => {}
        }
    });

    if let Some(port) = known_port {
        spawn_ready_waiter(
            inner.clone(),
            handle.clone(),
            key.to_string(),
            generation,
            port,
            ready_timeout,
        );
    }
}

fn pump<RT, RD>(
    inner: Arc<Inner>,
    handle: AppHandle<RT>,
    key: String,
    generation: u64,
    stream: &'static str,
    reader: RD,
    detect_port: bool,
) where
    RT: Runtime,
    RD: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tauri::async_runtime::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let text = line.trim_end().to_string();
            if text.is_empty() {
                continue;
            }
            push_log(&inner, &handle, &key, stream, &text);
            if detect_port {
                if let Some(port) = detect_port_in_line(&text) {
                    let should_wait = {
                        let procs = inner.procs.lock().unwrap();
                        match procs.get(&key) {
                            Some(entry) if entry.generation == generation => {
                                entry.status.port != Some(port)
                            }
                            _ => false,
                        }
                    };
                    if should_wait {
                        update_status(&inner, &handle, &key, generation, |status| {
                            status.port = Some(port);
                            status.detail = format!("dev server 报告端口 {port}，等待可访问");
                        });
                        spawn_ready_waiter(
                            inner.clone(),
                            handle.clone(),
                            key.clone(),
                            generation,
                            port,
                            FRONTEND_READY_TIMEOUT,
                        );
                    }
                }
            }
        }
    });
}

/// dev server 一直没有打印可识别的地址时（颜色码、自定义日志、静默模式），
/// 按扫描得到的提示端口兜底。只有该端口确实在听才采纳，避免把别人的端口当成自己的。
fn spawn_hint_fallback<RT: Runtime>(
    inner: Arc<Inner>,
    handle: AppHandle<RT>,
    key: String,
    generation: u64,
    hint: u16,
    timeout: Duration,
) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(HINT_FALLBACK_DELAY).await;

        let still_waiting = {
            let procs = inner.procs.lock().unwrap();
            match procs.get(&key) {
                Some(entry) if entry.generation == generation => {
                    entry.status.port.is_none() && entry.status.state == ProcState::Starting
                }
                _ => false,
            }
        };
        if !still_waiting {
            return;
        }

        let target = hint;
        let open = tokio::task::spawn_blocking(move || port_open(target))
            .await
            .unwrap_or(false);
        if !open {
            return;
        }

        update_status(&inner, &handle, &key, generation, |status| {
            status.port = Some(hint);
            status.detail = format!("没有读取到端口，按配置的 {hint} 探测到已在监听");
        });
        spawn_ready_waiter(inner, handle, key, generation, hint, timeout);
    });
}

fn spawn_ready_waiter<RT: Runtime>(
    inner: Arc<Inner>,
    handle: AppHandle<RT>,
    key: String,
    generation: u64,
    port: u16,
    timeout: Duration,
) {
    tauri::async_runtime::spawn(async move {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let state = {
                let procs = inner.procs.lock().unwrap();
                procs
                    .get(&key)
                    .filter(|entry| entry.generation == generation)
                    .map(|entry| entry.status.state)
            };
            match state {
                Some(state) if state.is_live() => {}
                _ => return,
            }

            if probe_port(port).await {
                update_status(&inner, &handle, &key, generation, |status| {
                    status.state = ProcState::Running;
                    status.port = Some(port);
                    status.detail = format!("端口 {port} 已可访问");
                });
                crate::gateway::request_sync(inner.clone(), handle.clone());
                return;
            }

            if tokio::time::Instant::now() >= deadline {
                // 同一入口可能已经从别的端口就绪（命令被覆盖时由日志发现），不要让旧端口判定失败。
                let settled = {
                    let procs = inner.procs.lock().unwrap();
                    procs
                        .get(&key)
                        .filter(|entry| entry.generation == generation)
                        .map(|entry| entry.status.port != Some(port))
                        .unwrap_or(true)
                };
                if settled {
                    return;
                }
                let detail = format!("端口 {port} 在 {} 秒内没有就绪", timeout.as_secs());
                set_state(&inner, &handle, &key, generation, ProcState::Failed, &detail);
                crate::gateway::request_sync(inner.clone(), handle.clone());
                return;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    });
}

/// 停止指定工作区里一个应用下所有由本启动器管理的入口。
pub async fn stop_app<RT: Runtime>(
    inner: Arc<Inner>,
    handle: AppHandle<RT>,
    workspace_id: &str,
    app_id: &str,
) {
    let prefix = format!("{workspace_id}::{app_id}::");
    let keys: Vec<String> = {
        let procs = inner.procs.lock().unwrap();
        procs
            .keys()
            .filter(|key| key.starts_with(&prefix))
            .cloned()
            .collect()
    };
    for key in keys {
        stop_key(&inner, &handle, &key);
    }
    crate::gateway::request_sync(inner.clone(), handle.clone());
}

/// 停止指定工作区里所有正在运行的入口（不影响其他工作区标签页）。
pub async fn stop_workspace<RT: Runtime>(
    inner: Arc<Inner>,
    handle: AppHandle<RT>,
    workspace_id: &str,
) {
    let prefix = format!("{workspace_id}::");
    let keys: Vec<String> = {
        let procs = inner.procs.lock().unwrap();
        procs
            .keys()
            .filter(|key| key.starts_with(&prefix))
            .cloned()
            .collect()
    };
    for key in keys {
        stop_key(&inner, &handle, &key);
    }
    crate::gateway::request_sync(inner.clone(), handle.clone());
}

/// 重启一个应用：先停掉它的全部入口，再由启动流程重新拉起。
///
/// `stop_key` 同步结束进程树，`start_target` 会重新 reclaim 端口并等待释放，
/// 因此这里不需要额外等待。
pub async fn restart_app<RT: Runtime>(
    inner: Arc<Inner>,
    handle: AppHandle<RT>,
    workspace_id: String,
    app: OwlApp,
) {
    stop_app(inner.clone(), handle.clone(), &workspace_id, &app.id).await;
    start_app(inner, handle, workspace_id, app).await;
}

/// 停一个入口并让网关丢掉对应路由。界面上的单行停止走这里。
pub async fn stop_target<RT: Runtime>(inner: Arc<Inner>, handle: AppHandle<RT>, key: &str) {
    stop_key(&inner, &handle, key);
    crate::gateway::request_sync(inner, handle);
}

/// 重启单个入口：只停它自己，再按同一个启动参数重新拉起。
pub async fn restart_target<RT: Runtime>(inner: Arc<Inner>, handle: AppHandle<RT>, spec: StartSpec) {
    stop_key(&inner, &handle, &spec.key);
    crate::gateway::request_sync(inner.clone(), handle.clone());
    start_target(inner, handle, spec).await;
}

pub async fn stop_all<RT: Runtime>(inner: Arc<Inner>, handle: AppHandle<RT>) {
    let keys: Vec<String> = {
        let procs = inner.procs.lock().unwrap();
        procs.keys().cloned().collect()
    };
    for key in keys {
        stop_key(&inner, &handle, &key);
    }
    crate::gateway::request_sync(inner.clone(), handle.clone());
}

/// 停一个入口：先置状态，再结束监听该端口的进程，以及本启动器拉起的进程树。
pub fn stop_key<RT: Runtime>(inner: &Arc<Inner>, handle: &AppHandle<RT>, key: &str) {
    let (pid, port) = {
        let mut procs = inner.procs.lock().unwrap();
        match procs.get_mut(key) {
            Some(entry) => {
                let pid = entry.status.pid;
                let port = entry.status.port;
                entry.status.state = ProcState::Stopped;
                entry.status.state_text = ProcState::Stopped.label().to_string();
                entry.status.detail = "已停止".to_string();
                entry.status.pid = None;
                (pid, port)
            }
            None => return,
        }
    };

    if let Some(port) = port {
        kill_listeners(port);
    }
    if let Some(pid) = pid {
        kill_tree(pid);
    }
    emit_current(inner, handle, key);
}

/// 窗口关闭时的同步清理：不等待异步任务，直接按 pid 结束进程树。
pub fn kill_all_blocking(inner: &Arc<Inner>) {
    inner.shutting_down.store(true, Ordering::SeqCst);
    let targets: Vec<(Option<u32>, Option<u16>)> = {
        let procs = inner.procs.lock().unwrap();
        procs
            .values()
            .map(|entry| (entry.status.pid, entry.status.port))
            .collect()
    };
    for (pid, port) in targets {
        if let Some(port) = port {
            kill_listeners(port);
        }
        if let Some(pid) = pid {
            kill_tree(pid);
        }
    }
    if let Ok(mut procs) = inner.procs.lock() {
        for entry in procs.values_mut() {
            entry.status.state = ProcState::Stopped;
            entry.status.state_text = ProcState::Stopped.label().to_string();
            entry.status.pid = None;
        }
    }
}

pub fn statuses(inner: &Arc<Inner>) -> Vec<ProcStatus> {
    let procs = inner.procs.lock().unwrap();
    let mut list: Vec<ProcStatus> = procs.values().map(|entry| entry.status.clone()).collect();
    list.sort_by(|a, b| a.key.cmp(&b.key));
    list
}

pub fn push_log<RT: Runtime>(
    inner: &Arc<Inner>,
    handle: &AppHandle<RT>,
    key: &str,
    stream: &str,
    text: &str,
) {
    let line = LogLine {
        seq: inner.seq.fetch_add(1, Ordering::Relaxed),
        stream: stream.to_string(),
        text: strip_ansi(text),
    };
    {
        let mut logs = inner.logs.lock().unwrap();
        let buffer = logs.entry(key.to_string()).or_default();
        buffer.push_back(line.clone());
        while buffer.len() > LOG_LIMIT {
            buffer.pop_front();
        }
    }
    let payload = LogPayload {
        key: key.to_string(),
        line,
    };
    let _ = handle.emit(EVT_LOG, payload);
}

pub fn set_state<RT: Runtime>(
    inner: &Arc<Inner>,
    handle: &AppHandle<RT>,
    key: &str,
    generation: u64,
    state: ProcState,
    detail: &str,
) {
    update_status(inner, handle, key, generation, |status| {
        status.state = state;
        status.detail = detail.to_string();
        if !state.is_live() {
            status.pid = None;
        }
    });
}

pub fn update_status<RT: Runtime, F>(
    inner: &Arc<Inner>,
    handle: &AppHandle<RT>,
    key: &str,
    generation: u64,
    update: F,
) where
    F: FnOnce(&mut ProcStatus),
{
    let snapshot = {
        let mut procs = inner.procs.lock().unwrap();
        let Some(entry) = procs.get_mut(key) else {
            return;
        };
        // 重启后旧进程的回调已经过期，不能覆盖新一轮的状态。
        if entry.generation != generation {
            return;
        }
        update(&mut entry.status);
        entry.status.state_text = entry.status.state.label().to_string();
        entry.status.clone()
    };
    let _ = handle.emit(EVT_STATUS, snapshot);
}

fn emit_current<RT: Runtime>(inner: &Arc<Inner>, handle: &AppHandle<RT>, key: &str) {
    let snapshot = {
        let procs = inner.procs.lock().unwrap();
        procs.get(key).map(|entry| entry.status.clone())
    };
    if let Some(status) = snapshot {
        let _ = handle.emit(EVT_STATUS, status);
    }
}

/// 去掉 ANSI 颜色与光标控制序列。
///
/// Nuxt/Nitro 会把颜色码插在 URL 中间（`http://\x1b[0m0.0.0.0:3001`），不清理既认不出端口，
/// 日志面板里也全是 `[32m` 这类噪音。
pub fn strip_ansi(text: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"\x1b\[[0-9;?]*[a-zA-Z]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[()][A-Za-z0-9]")
            .unwrap()
    });
    if !text.contains('\x1b') {
        return text.to_string();
    }
    re.replace_all(text, "").into_owned()
}

/// dev server 打印的地址里带实际端口，这是唯一可靠的发现方式。
pub fn detect_port_in_line(line: &str) -> Option<u16> {
    static WITH_SCHEME: OnceLock<Regex> = OnceLock::new();
    static BARE_HOST: OnceLock<Regex> = OnceLock::new();
    let clean = strip_ansi(line);

    // 优先认带协议的完整地址：`http://localhost:8851/`、`http://0.0.0.0:3001/`。
    let with_scheme = WITH_SCHEME.get_or_init(|| {
        Regex::new(r"https?://(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::\]):(\d{2,5})").unwrap()
    });
    if let Some(port) = with_scheme
        .captures(&clean)
        .and_then(|caps| caps.get(1))
        .and_then(|value| value.as_str().parse::<u16>().ok())
    {
        return Some(port);
    }

    // 兜底：Vite/Nitro 有时只打印 `0.0.0.0:3001`，没有协议前缀。
    let bare_host = BARE_HOST.get_or_init(|| {
        Regex::new(r"(?:localhost|(?:\d{1,3}\.){3}\d{1,3}):(\d{2,5})\b").unwrap()
    });
    bare_host
        .captures(&clean)
        .and_then(|caps| caps.get(1))
        .and_then(|value| value.as_str().parse::<u16>().ok())
        .filter(|port| *port >= 1024)
}

pub fn port_open(port: u16) -> bool {
    let Ok(addrs) = ("127.0.0.1", port).to_socket_addrs() else {
        return false;
    };
    for addr in addrs {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok() {
            return true;
        }
    }
    false
}

async fn probe_port(port: u16) -> bool {
    matches!(
        tokio::time::timeout(
            Duration::from_millis(400),
            tokio::net::TcpStream::connect(("127.0.0.1", port))
        )
        .await,
        Ok(Ok(_))
    )
}

fn kill_tree(pid: u32) {
    if pid <= 4 || pid == std::process::id() {
        return;
    }
    let _ = background::command("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// 结束正在监听 `port` 的进程。端口低于 1024 不动，避免误杀系统服务。
fn kill_listeners(port: u16) {
    if port < 1024 {
        return;
    }
    for pid in listening_pids(port) {
        kill_tree(pid);
    }
}

/// 启动前清掉占用端口的进程，并等到端口放开。有端口没放开就返回 false。
async fn reclaim_ports(ports: &[u16]) -> bool {
    for port in ports.iter().copied().filter(|port| *port >= 1024) {
        let target = port;
        let _ = tokio::task::spawn_blocking(move || kill_listeners(target)).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while port_open(port) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        if port_open(port) {
            return false;
        }
    }
    true
}

/// 从 `netstat -ano` 里找出监听指定端口的进程。系统进程（pid ≤ 4）排除。
fn listening_pids(port: u16) -> Vec<u32> {
    let output = background::command("netstat")
        .args(["-ano", "-p", "tcp"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    parse_listening_pids(&String::from_utf8_lossy(&output.stdout), port)
}

fn parse_listening_pids(text: &str, port: u16) -> Vec<u32> {
    let mut pids = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(proto) = parts.next() else {
            continue;
        };
        if !proto.eq_ignore_ascii_case("TCP") {
            continue;
        }
        let Some(local) = parts.next() else {
            continue;
        };
        let Some(local_port) = local.rsplit(':').next() else {
            continue;
        };
        if local_port != port.to_string() {
            continue;
        }
        let Some(_foreign) = parts.next() else {
            continue;
        };
        let Some(state) = parts.next() else {
            continue;
        };
        if !state.eq_ignore_ascii_case("LISTENING") {
            continue;
        }
        let Some(pid_text) = parts.next() else {
            continue;
        };
        let Ok(pid) = pid_text.parse::<u32>() else {
            continue;
        };
        if pid > 4 && pid != std::process::id() && !pids.contains(&pid) {
            pids.push(pid);
        }
    }
    pids
}

/// Go 解析顺序：PATH → `%USERPROFILE%\sdk\go*`（取最高版本）→ 默认安装目录。
pub fn resolve_go() -> Option<PathBuf> {
    if let Some(found) = find_on_path("go") {
        return Some(found);
    }

    if let Some(home) = std::env::var_os("USERPROFILE") {
        let sdk = PathBuf::from(home).join("sdk");
        let mut best: Option<(Vec<u32>, PathBuf)> = None;
        if let Ok(entries) = fs::read_dir(&sdk) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with("go") {
                    continue;
                }
                let exe = entry.path().join("bin").join(if cfg!(windows) { "go.exe" } else { "go" });
                if !exe.is_file() {
                    continue;
                }
                let version = version_numbers(&name);
                if best.as_ref().map(|(current, _)| version > *current).unwrap_or(true) {
                    best = Some((version, exe));
                }
            }
        }
        if let Some((_, path)) = best {
            return Some(path);
        }
    }

    let fallback = PathBuf::from(if cfg!(windows) {
        r"C:\Program Files\Go\bin\go.exe"
    } else {
        "/usr/local/go/bin/go"
    });
    fallback.is_file().then_some(fallback)
}

fn version_numbers(text: &str) -> Vec<u32> {
    text.split(|ch: char| !ch.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<u32>().ok())
        .collect()
}

fn find_on_path(name: &str) -> Option<PathBuf> {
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

/// 前端统一经 `cmd /C` 拉起，Windows 下 `.cmd` 才能被执行。
fn resolve_frontend_command() -> Option<(String, Vec<String>)> {
    let pnpm = find_on_path("pnpm")?;
    #[cfg(windows)]
    {
        Some((
            "cmd".to_string(),
            vec![
                "/C".to_string(),
                pnpm.to_string_lossy().into_owned(),
                "dev".to_string(),
            ],
        ))
    }
    #[cfg(not(windows))]
    {
        Some((pnpm.to_string_lossy().into_owned(), vec!["dev".to_string()]))
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .unwrap_or(0)
}

/// 清空应用前的旧日志，界面上重新启动时不会混着上一次的输出。
pub fn clear_logs(inner: &Arc<Inner>, key: &str) {
    let mut logs = inner.logs.lock().unwrap();
    logs.remove(key);
}

pub fn logs(inner: &Arc<Inner>, key: &str) -> Vec<LogLine> {
    let logs = inner.logs.lock().unwrap();
    logs.get(key)
        .map(|buffer| buffer.iter().cloned().collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn detects_port_from_builder_line() {
        assert_eq!(
            detect_port_in_line("[owl-ui-builder] quality → http://localhost:8851/  （标题：项目质量管理）"),
            Some(8851)
        );
        assert_eq!(detect_port_in_line("Local: http://127.0.0.1:5173/"), Some(5173));
        assert_eq!(detect_port_in_line("no address here"), None);
    }

    /// Nitro 把颜色码插在 URL 内部，实际行里没有连续的 `http://0.0.0.0:3001`。
    #[test]
    fn strips_ansi_before_detecting_port() {
        let nuxt = "\x1b[32mℹ\x1b[39m \x1b[36m[uplink]\x1b[39m Local: \x1b[36m\x1b[4mhttp://\x1b[39m\x1b[0m\x1b[1m\x1b[22m0.0.0.0:\x1b[39m\x1b[1m\x1b[22m3001\x1b[39m\x1b[0m\x1b[1m\x1b[22m/\x1b[39m";
        assert_eq!(detect_port_in_line(nuxt), Some(3001));
        assert_eq!(strip_ansi(nuxt), "ℹ [uplink] Local: http://0.0.0.0:3001/");
    }

    /// 没有协议前缀时按 host:port 兜底，但不能把时间戳、版本号当成端口。
    #[test]
    fn detects_bare_host_port_without_scheme() {
        assert_eq!(detect_port_in_line("  ➜  http://0.0.0.0:5173/"), Some(5173));
        assert_eq!(detect_port_in_line("listening on 0.0.0.0:4321"), Some(4321));
        assert_eq!(detect_port_in_line("started at 12:34:56"), None);
        assert_eq!(detect_port_in_line("version 1.2.3:456"), None);
    }

    #[test]
    fn parses_listening_pid_for_exact_port() {
        let text = "\
  TCP    0.0.0.0:8003           0.0.0.0:0              LISTENING       4321
  TCP    127.0.0.1:80030        0.0.0.0:0              LISTENING       9999
  TCP    [::]:8003              [::]:0                 LISTENING       4321
  TCP    0.0.0.0:135            0.0.0.0:0              LISTENING       4
";
        assert_eq!(parse_listening_pids(text, 8003), vec![4321]);
        assert!(parse_listening_pids(text, 80).is_empty());
    }

    #[test]
    fn sorts_go_versions_numerically() {
        assert!(version_numbers("go1.26.6") > version_numbers("go1.24.5"));
    }

    fn demo_app() -> OwlApp {
        OwlApp {
            id: "demo".to_string(),
            name: "demo".to_string(),
            title: "Demo".to_string(),
            dir: "demo".to_string(),
            rel_dir: "demo".to_string(),
            has_backend: true,
            backend_port: Some(8003),
            backend_domain: "demo-api.bitlabs.test".to_string(),
            fronts: vec![
                crate::models::FrontendTarget {
                    key: "admin".to_string(),
                    role: "管理端".to_string(),
                    dir: "demo/frontend/admin".to_string(),
                    rel_dir: "frontend/admin".to_string(),
                    title: "Demo".to_string(),
                    system: "demo".to_string(),
                    port_hint: 5173,
                    domain: "demo.bitlabs.test".to_string(),
                    external: false,
                },
                crate::models::FrontendTarget {
                    key: "site".to_string(),
                    role: "站点".to_string(),
                    dir: "sites/forum".to_string(),
                    rel_dir: "sites/forum".to_string(),
                    title: "论坛".to_string(),
                    system: "forum".to_string(),
                    port_hint: 3001,
                    domain: "forum.bitlabs.test".to_string(),
                    external: true,
                },
            ],
            warnings: Vec::new(),
        }
    }

    /// 整应用启动与单入口启动共用同一份入口定义，界面上的行 key 必须能在这里找到。
    #[test]
    fn app_specs_cover_backend_and_frontends() {
        let specs = app_specs("ws-1", &demo_app(), &HashMap::new());
        let keys: Vec<&str> = specs.iter().map(|spec| spec.key.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "ws-1::demo::backend",
                "ws-1::demo::front::admin",
                "ws-1::demo::front::site"
            ]
        );
        assert_eq!(specs[1].target_key, "demo::front::admin");
        assert_eq!(specs[1].label, "Demo · 管理端");

        // 外部站点的代理目标跟随应用后端端口，单行启动也要带上。
        match &specs[2].target {
            Target::Frontend {
                port_hint,
                api_origin,
            } => {
                assert_eq!(*port_hint, 3001);
                assert_eq!(api_origin.as_deref(), Some("http://127.0.0.1:8003"));
            }
            other => panic!("第三个入口应是前端：{other:?}"),
        }
        // 应用内前端不注入代理目标，仍用自己 `.env` 里的配置。
        match &specs[1].target {
            Target::Frontend { api_origin, .. } => assert!(api_origin.is_none()),
            other => panic!("第二个入口应是前端：{other:?}"),
        }
    }

    /// 启动配置按入口 key 落到各自的 spec 上，拼错的 key 不会顺手套给别的入口。
    #[test]
    fn overrides_attach_to_the_matching_entry_only() {
        let mut overrides = HashMap::new();
        overrides.insert(
            "demo::front::admin".to_string(),
            TargetOverrides {
                command: Some("node".to_string()),
                args: vec!["dev-server.cjs".to_string(), "--port".to_string()],
                env: Default::default(),
            },
        );
        // 未扫描到的 key 不应该影响任何入口。
        overrides.insert(
            "demo::front::ghost".to_string(),
            TargetOverrides {
                command: Some("bogus".to_string()),
                ..TargetOverrides::default()
            },
        );

        let specs = app_specs("ws-1", &demo_app(), &overrides);
        assert!(specs[0].overrides.is_default());
        assert_eq!(specs[1].overrides.command.as_deref(), Some("node"));
        assert_eq!(specs[1].overrides.args, vec!["dev-server.cjs", "--port"]);
        assert!(specs[2].overrides.is_default());
    }

    /// 覆盖了命令就按用户的命令和参数拉起；参数为空表示不带参数，不沿用 `run .` 这类默认值。
    #[test]
    fn overridden_command_replaces_default_invocation() {
        let mut overrides = HashMap::new();
        overrides.insert(
            "demo::backend".to_string(),
            TargetOverrides {
                command: Some("  air  ".to_string()),
                args: vec!["-c".to_string(), "air.toml".to_string()],
                env: Default::default(),
            },
        );
        let specs = app_specs("ws-1", &demo_app(), &overrides);
        let invocation = resolve_invocation(&specs[0]).expect("覆盖了命令就不该再去找 go");
        assert_eq!(invocation.program, "air");
        assert_eq!(invocation.args, vec!["-c", "air.toml"]);

        let bare = TargetOverrides {
            command: Some("go".to_string()),
            ..TargetOverrides::default()
        };
        overrides.insert("demo::backend".to_string(), bare);
        let specs = app_specs("ws-1", &demo_app(), &overrides);
        let invocation = resolve_invocation(&specs[0]).expect("命令存在即可解析");
        assert_eq!(invocation.program, "go");
        assert!(invocation.args.is_empty());
    }

    /// Windows 的 `.cmd` / `.bat` 必须经 `cmd /C`，否则创建进程直接失败。
    #[test]
    fn wraps_windows_batch_scripts() {
        let wrapped = wrap_script("C:\\tools\\run.cmd", vec!["--fast".to_string()]);
        #[cfg(windows)]
        {
            assert_eq!(wrapped.program, "cmd");
            assert_eq!(wrapped.args, vec!["/C", "C:\\tools\\run.cmd", "--fast"]);
        }
        #[cfg(not(windows))]
        {
            assert_eq!(wrapped.program, "C:\\tools\\run.cmd");
            assert_eq!(wrapped.args, vec!["--fast"]);
        }
    }

    /// 回显的是当前真正会执行的命令：没有覆盖时给出扫描默认值，覆盖后给出用户值。
    #[test]
    fn describes_default_and_custom_launch() {
        let specs = app_specs("ws-1", &demo_app(), &HashMap::new());
        let launch = describe_target(&specs[0]);
        assert_eq!(launch.command, "go");
        assert_eq!(launch.args, vec!["run", "."]);
        assert_eq!(launch.default_command, "go");
        assert!(!launch.custom);

        let mut overrides = HashMap::new();
        overrides.insert(
            "demo::backend".to_string(),
            TargetOverrides {
                command: Some("node".to_string()),
                args: vec!["server.cjs".to_string()],
                env: BTreeMap::from([("DEBUG".to_string(), "1".to_string())]),
            },
        );
        let specs = app_specs("ws-1", &demo_app(), &overrides);
        let launch = describe_target(&specs[0]);
        assert_eq!(launch.command, "node");
        assert_eq!(launch.resolved, "node server.cjs");
        assert!(launch.ready);
        assert!(launch.custom);
        // 恢复默认的目标始终是扫描出来的默认值，不随覆盖变化。
        assert_eq!(launch.default_command, "go");
        assert_eq!(launch.default_args, vec!["run", "."]);
        assert_eq!(launch.env.get("DEBUG").map(String::as_str), Some("1"));
    }

    /// 含空格的参数要加引号；只覆盖环境变量时命令与参数仍回显默认值。
    #[test]
    fn quotes_args_and_keeps_default_command_for_env_only() {
        let mut overrides = HashMap::new();
        overrides.insert(
            "demo::front::admin".to_string(),
            TargetOverrides {
                command: Some("node".to_string()),
                args: vec!["my server.cjs".to_string()],
                env: BTreeMap::new(),
            },
        );
        let specs = app_specs("ws-1", &demo_app(), &overrides);
        assert_eq!(
            describe_target(&specs[1]).resolved,
            "node \"my server.cjs\""
        );

        let mut only_env = HashMap::new();
        only_env.insert(
            "demo::front::admin".to_string(),
            TargetOverrides {
                env: BTreeMap::from([("NUXT_API_ORIGIN".to_string(), "http://x".to_string())]),
                ..TargetOverrides::default()
            },
        );
        let specs = app_specs("ws-1", &demo_app(), &only_env);
        let launch = describe_target(&specs[1]);
        assert_eq!(launch.command, "pnpm");
        assert_eq!(launch.args, vec!["dev"]);
        assert_eq!(launch.env.len(), 1);
        assert!(launch.custom);
    }
}

/// 无窗口环境下的进程管道测试：真实拉起一个 node 进程，验证端口发现、日志、状态与进程树停止。
#[cfg(test)]
mod runtime_tests {
    use super::*;
    use crate::models::{FrontendTarget, LauncherConfig, WorkspaceConfig};
    use crate::state::ManagedProc;
    use std::fs;

    struct Fixture {
        root: PathBuf,
        inner: Arc<Inner>,
        app: tauri::App<tauri::test::MockRuntime>,
    }

    impl Fixture {
        fn handle(&self) -> tauri::AppHandle<tauri::test::MockRuntime> {
            self.app.handle().clone()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.root).ok();
        }
    }

    fn setup(name: &str) -> Fixture {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("process-test")
            .join(format!("{}-{}", name, std::process::id()));
        fs::remove_dir_all(&root).ok();
        // 有 dev 目录但没有 Caddyfile：路由文件会写，但不会真的去重启本机网关。
        let dev_dir = root.join("dev");
        fs::create_dir_all(&dev_dir).unwrap();

        let inner = Arc::new(Inner::new(
            LauncherConfig {
                workspaces: vec![WorkspaceConfig {
                    id: "ws-1".to_string(),
                    name: "test".to_string(),
                    root: root.to_string_lossy().into_owned(),
                    ..WorkspaceConfig::default()
                }],
                active_workspace: Some("ws-1".to_string()),
                ..LauncherConfig::default()
            },
            root.clone(),
            dev_dir,
        ));
        let app = tauri::test::mock_app();
        Fixture { root, inner, app }
    }

    fn seed(inner: &Arc<Inner>, key: &str, domain: Option<&str>) -> u64 {
        let generation = inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (ws_id, target_key) = split_runtime_key(key).unwrap_or(("ws-1", key));
        inner.procs.lock().unwrap().insert(
            key.to_string(),
            ManagedProc {
                status: ProcStatus {
                    key: key.to_string(),
                    workspace_id: ws_id.to_string(),
                    target_key: target_key.to_string(),
                    app_id: "demo".to_string(),
                    kind: "backend".to_string(),
                    label: "测试".to_string(),
                    state: ProcState::Starting,
                    state_text: "启动中".to_string(),
                    port: None,
                    domain: domain.map(|value| value.to_string()),
                    detail: String::new(),
                    pid: None,
                    started_at: None,
                },
                generation,
            },
        );
        generation
    }

    fn free_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    }

    async fn wait_until<F: Fn() -> bool>(timeout: Duration, check: F) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            if check() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        check()
    }

    fn write_server(root: &Path, name: &str, port: u16, announce: bool) -> PathBuf {
        // .cjs：外层 package.json 声明了 "type": "module"，这里要用 CommonJS 的 require。
        let script = root.join(format!("{name}.cjs"));
        let body = if announce {
            format!(
                "console.log('[owl-ui-builder] demo → http://localhost:{port}/');\n\
                 require('http').createServer((req, res) => res.end('ok')).listen({port}, '127.0.0.1');\n"
            )
        } else {
            format!(
                "require('http').createServer((req, res) => res.end('ok')).listen({port}, '127.0.0.1', () => console.log('listening {port}'));\n"
            )
        };
        fs::write(&script, body).unwrap();
        script
    }

    fn node(script: &Path) -> Command {
        let mut command = Command::from(background::command("node"));
        command.arg(script);
        command
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn backend_with_known_port_becomes_running_and_stops() {
        let fixture = setup("backend");
        let port = free_port();
        let script = write_server(&fixture.root, "backend-server", port, false);
        let key = runtime_key("ws-1", &backend_key("demo"));
        let generation = seed(&fixture.inner, &key, Some("demo-api.bitlabs.test"));

        spawn_process(
            fixture.inner.clone(),
            fixture.handle(),
            &key,
            generation,
            node(&script),
            &fixture.root,
            Some(port),
            false,
            Duration::from_secs(15),
        )
        .await;

        let inner = fixture.inner.clone();
        let key_clone = key.clone();
        let running = wait_until(Duration::from_secs(15), move || {
            let procs = inner.procs.lock().unwrap();
            procs
                .get(&key_clone)
                .map(|entry| entry.status.state == ProcState::Running)
                .unwrap_or(false)
        })
        .await;
        let detail = {
            let procs = fixture.inner.procs.lock().unwrap();
            procs
                .get(&key)
                .map(|entry| format!("{:?} / {}", entry.status.state, entry.status.detail))
                .unwrap_or_else(|| "没有状态".to_string())
        };
        assert!(
            running,
            "后端端口就绪后应转为运行中：{detail}；日志={:?}",
            logs(&fixture.inner, &key)
        );

        let logged = !logs(&fixture.inner, &key).is_empty();
        assert!(logged, "进程输出必须进入日志缓冲");

        let fragment = fixture.root.join("dev/owl-launcher.caddy");
        let written = wait_until(Duration::from_secs(10), || {
            fs::read_to_string(&fragment)
                .map(|text| text.contains(&format!("127.0.0.1:{port}")))
                .unwrap_or(false)
        })
        .await;
        assert!(written, "运行中的入口必须写入动态路由");

        stop_key(&fixture.inner, &fixture.handle(), &key);
        let closed = wait_until(Duration::from_secs(10), move || !port_open(port)).await;
        assert!(closed, "停止后进程树必须结束，端口释放");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn frontend_port_is_detected_from_stdout() {
        let fixture = setup("frontend");
        let port = free_port();
        let script = write_server(&fixture.root, "frontend-server", port, true);
        let key = runtime_key("ws-1", &frontend_key("demo", "admin"));
        let generation = seed(&fixture.inner, &key, Some("demo.bitlabs.test"));

        spawn_process(
            fixture.inner.clone(),
            fixture.handle(),
            &key,
            generation,
            node(&script),
            &fixture.root,
            None,
            true,
            Duration::from_secs(15),
        )
        .await;

        let inner = fixture.inner.clone();
        let key_clone = key.clone();
        let detected = wait_until(Duration::from_secs(15), move || {
            let procs = inner.procs.lock().unwrap();
            procs
                .get(&key_clone)
                .map(|entry| {
                    entry.status.state == ProcState::Running && entry.status.port == Some(port)
                })
                .unwrap_or(false)
        })
        .await;
        assert!(detected, "frontend 要从 stdout 解析出实际端口并转为运行中");

        stop_key(&fixture.inner, &fixture.handle(), &key);
        let closed = wait_until(Duration::from_secs(10), move || !port_open(port)).await;
        assert!(closed, "停止后端口释放");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stop_kills_foreign_listener_on_the_port() {
        let fixture = setup("foreign");
        let port = free_port();
        let script = write_server(&fixture.root, "foreign-server", port, false);
        let mut outsider = node(&script)
            .current_dir(&fixture.root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let opened = wait_until(Duration::from_secs(10), move || port_open(port)).await;
        assert!(opened, "外部进程应先占住端口");

        let key = runtime_key("ws-1", &backend_key("demo"));
        seed(&fixture.inner, &key, Some("demo-api.bitlabs.test"));
        {
            let mut procs = fixture.inner.procs.lock().unwrap();
            let entry = procs.get_mut(&key).unwrap();
            entry.status.state = ProcState::External;
            entry.status.port = Some(port);
            entry.status.pid = None;
        }

        stop_key(&fixture.inner, &fixture.handle(), &key);
        let closed = wait_until(Duration::from_secs(10), move || !port_open(port)).await;
        if !closed {
            outsider.start_kill().ok();
        }
        let _ = outsider.wait().await;
        assert!(closed, "停止必须结束监听该端口的外部进程");
    }

    /// 单行停止只结束自己那一行，同一应用的其他入口继续运行。
    #[tokio::test(flavor = "multi_thread")]
    async fn stop_target_keeps_sibling_entry_running() {
        let fixture = setup("target-stop");
        // 两个端口同时占位再释放，避免两次 free_port 拿到同一个端口。
        let (backend_port, admin_port) = {
            let first = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let second = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            (
                first.local_addr().unwrap().port(),
                second.local_addr().unwrap().port(),
            )
        };
        let backend_script = write_server(&fixture.root, "backend-server", backend_port, false);
        let admin_script = write_server(&fixture.root, "admin-server", admin_port, false);

        let backend = runtime_key("ws-1", &backend_key("demo"));
        let admin = runtime_key("ws-1", &frontend_key("demo", "admin"));
        let backend_generation = seed(&fixture.inner, &backend, Some("demo-api.bitlabs.test"));
        let admin_generation = seed(&fixture.inner, &admin, Some("demo.bitlabs.test"));

        spawn_process(
            fixture.inner.clone(),
            fixture.handle(),
            &backend,
            backend_generation,
            node(&backend_script),
            &fixture.root,
            Some(backend_port),
            false,
            Duration::from_secs(15),
        )
        .await;
        spawn_process(
            fixture.inner.clone(),
            fixture.handle(),
            &admin,
            admin_generation,
            node(&admin_script),
            &fixture.root,
            Some(admin_port),
            false,
            Duration::from_secs(15),
        )
        .await;

        let inner = fixture.inner.clone();
        let backend_key_ref = backend.clone();
        let admin_key_ref = admin.clone();
        let live = wait_until(Duration::from_secs(15), move || {
            let procs = inner.procs.lock().unwrap();
            [&backend_key_ref, &admin_key_ref].iter().all(|key| {
                procs
                    .get(*key)
                    .map(|entry| entry.status.state == ProcState::Running)
                    .unwrap_or(false)
            })
        })
        .await;
        if !live {
            let detail = {
                let procs = fixture.inner.procs.lock().unwrap();
                [&backend, &admin]
                    .iter()
                    .map(|key| {
                        procs
                            .get(*key)
                            .map(|entry| {
                                format!("{key}: {:?} / {}", entry.status.state, entry.status.detail)
                            })
                            .unwrap_or_else(|| format!("{key}: 没有状态"))
                    })
                    .collect::<Vec<_>>()
                    .join("；")
            };
            stop_key(&fixture.inner, &fixture.handle(), &backend);
            stop_key(&fixture.inner, &fixture.handle(), &admin);
            panic!("两个入口都应先进入运行中：{detail}");
        }

        stop_target(fixture.inner.clone(), fixture.handle(), &backend).await;

        let closed = wait_until(Duration::from_secs(10), move || !port_open(backend_port)).await;
        assert!(closed, "被停止那一行的端口必须释放");
        assert!(port_open(admin_port), "同一应用的另一行不能被连带停掉");

        let sibling_state = {
            let procs = fixture.inner.procs.lock().unwrap();
            procs.get(&admin).map(|entry| entry.status.state)
        };
        assert_eq!(sibling_state, Some(ProcState::Running));

        stop_key(&fixture.inner, &fixture.handle(), &admin);
        let _ = wait_until(Duration::from_secs(10), move || !port_open(admin_port)).await;
    }

    /// 覆盖的命令与参数真正被执行，环境变量也传进了子进程。
    #[tokio::test(flavor = "multi_thread")]
    async fn overridden_command_and_env_are_used() {
        let fixture = setup("override");
        let port = free_port();
        let script = fixture.root.join("custom-server.cjs");
        fs::write(
            &script,
            format!(
                "console.log('tag=' + process.env.OWL_TEST_TAG);\n\
                 console.log('[owl-ui-builder] demo → http://localhost:{port}/');\n\
                 require('http').createServer((req, res) => res.end('ok')).listen({port}, '127.0.0.1');\n"
            ),
        )
        .unwrap();

        let app = OwlApp {
            id: "demo".to_string(),
            name: "demo".to_string(),
            title: "Demo".to_string(),
            dir: fixture.root.to_string_lossy().into_owned(),
            rel_dir: "demo".to_string(),
            has_backend: true,
            backend_port: Some(port),
            backend_domain: "demo-api.bitlabs.test".to_string(),
            fronts: Vec::<FrontendTarget>::new(),
            warnings: Vec::new(),
        };

        let mut env = std::collections::BTreeMap::new();
        env.insert("OWL_TEST_TAG".to_string(), "hello-override".to_string());
        let mut overrides = HashMap::new();
        overrides.insert(
            "demo::backend".to_string(),
            TargetOverrides {
                command: Some("node".to_string()),
                args: vec![script.to_string_lossy().into_owned()],
                env,
            },
        );

        let specs = app_specs("ws-1", &app, &overrides);
        assert_eq!(specs.len(), 1, "没有前端时只有后端一个入口");
        start_target(fixture.inner.clone(), fixture.handle(), specs[0].clone()).await;

        let inner = fixture.inner.clone();
        let key = specs[0].key.clone();
        let key_clone = key.clone();
        let running = wait_until(Duration::from_secs(15), move || {
            let procs = inner.procs.lock().unwrap();
            procs
                .get(&key_clone)
                .map(|entry| entry.status.state == ProcState::Running && entry.status.port == Some(port))
                .unwrap_or(false)
        })
        .await;

        let logged = logs(&fixture.inner, &key)
            .iter()
            .any(|line| line.text.contains("tag=hello-override"));
        let detail = {
            let procs = fixture.inner.procs.lock().unwrap();
            procs
                .get(&key)
                .map(|entry| format!("{:?} / {}", entry.status.state, entry.status.detail))
                .unwrap_or_else(|| "没有状态".to_string())
        };
        stop_key(&fixture.inner, &fixture.handle(), &key);

        assert!(logged, "环境变量必须传进被覆盖的命令；日志={:?}", logs(&fixture.inner, &key));
        assert!(running, "覆盖命令后仍应按打印的地址转为运行中：{detail}");
    }

    /// 重启复用同一个 key：旧进程的退出回调不能覆盖新一代的状态。
    #[tokio::test(flavor = "multi_thread")]
    async fn stale_generation_cannot_overwrite_restarted_entry() {
        let fixture = setup("generation");
        let key = runtime_key("ws-1", &backend_key("demo"));
        let old_generation = seed(&fixture.inner, &key, Some("demo-api.bitlabs.test"));

        // 模拟重启：同一入口换到新一代并已进入运行中。
        let generation = fixture.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut procs = fixture.inner.procs.lock().unwrap();
            let entry = procs.get_mut(&key).unwrap();
            entry.generation = generation;
            entry.status.state = ProcState::Running;
            entry.status.detail = "端口 12345 已可访问".to_string();
        }

        set_state(
            &fixture.inner,
            &fixture.handle(),
            &key,
            old_generation,
            ProcState::Failed,
            "旧进程已退出",
        );

        let status = {
            let procs = fixture.inner.procs.lock().unwrap();
            procs.get(&key).map(|entry| entry.status.clone()).unwrap()
        };
        assert_eq!(status.state, ProcState::Running);
        assert_eq!(status.detail, "端口 12345 已可访问");
    }
}
