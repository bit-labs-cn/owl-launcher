use crate::background;
use crate::config;
use crate::gateway;
use crate::models::{
    GatewayStatus, LauncherConfig, LogLine, OwlApp, ProcStatus, SiteInfo, TargetLaunch,
    TargetOverrides, WorkspaceConfig, WorkspaceSnapshot,
};
use crate::process;
use crate::scan;
use crate::state::{AppState, Inner, ScannedWorkspace};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

fn resolve_workspace_id(
    inner: &Arc<Inner>,
    workspace_id: Option<String>,
) -> Option<String> {
    if let Some(id) = workspace_id.filter(|value| !value.trim().is_empty()) {
        return Some(id);
    }
    inner.cfg.lock().unwrap().active_workspace.clone()
}

fn require_workspace_id(
    inner: &Arc<Inner>,
    workspace_id: Option<String>,
) -> Result<String, String> {
    resolve_workspace_id(inner, workspace_id)
        .ok_or_else(|| "还没有打开的工作区：请先选择一个包含 owl 应用的目录".to_string())
}

/// 扫描结果叠加域名覆盖与冲突提示，界面和启动流程都从这里取数据。
fn decorated(inner: &Arc<Inner>, workspace_id: &str) -> Vec<OwlApp> {
    let (ws, expose_api_domain, domain_suffix) = {
        let cfg = inner.cfg.lock().unwrap();
        let Some(ws) = cfg.get_workspace(workspace_id).cloned() else {
            return Vec::new();
        };
        (ws, cfg.expose_api_domain, cfg.domain_suffix.clone())
    };
    let (raw, sites) = {
        let scanned = inner.scanned.lock().unwrap();
        scanned
            .get(workspace_id)
            .map(|item| (item.apps.clone(), item.sites.clone()))
            .unwrap_or_default()
    };
    let mut apps = scan::apply_overrides(&raw, &ws, expose_api_domain);
    scan::attach_sites(&mut apps, &sites, &ws, &domain_suffix);
    annotate(&mut apps);
    sort_by_port(&mut apps);
    apps
}

fn decorated_sites(inner: &Arc<Inner>, workspace_id: &str) -> Vec<SiteInfo> {
    let (ws, expose_api_domain) = {
        let cfg = inner.cfg.lock().unwrap();
        let Some(ws) = cfg.get_workspace(workspace_id).cloned() else {
            return Vec::new();
        };
        (ws, cfg.expose_api_domain)
    };
    let (raw, sites) = {
        let scanned = inner.scanned.lock().unwrap();
        scanned
            .get(workspace_id)
            .map(|item| (item.apps.clone(), item.sites.clone()))
            .unwrap_or_default()
    };
    let apps = scan::apply_overrides(&raw, &ws, expose_api_domain);
    let links = scan::resolve_links(&sites, &apps, &ws);

    sites
        .into_iter()
        .map(|mut site| {
            site.attached_app = links.get(&site.id).cloned().flatten();
            site.linked_manually = ws.site_links.contains_key(&site.id);
            site
        })
        .collect()
}

fn workspace_launches(inner: &Arc<Inner>, workspace_id: &str) -> Vec<TargetLaunch> {
    let overrides = {
        let cfg = inner.cfg.lock().unwrap();
        cfg.get_workspace(workspace_id)
            .map(|ws| ws.targets.clone())
            .unwrap_or_default()
    };
    decorated(inner, workspace_id)
        .iter()
        .flat_map(|app| process::app_specs(workspace_id, app, &overrides))
        .map(|spec| process::describe_target(&spec))
        .collect()
}

fn build_snapshot(inner: &Arc<Inner>, workspace_id: Option<&str>) -> WorkspaceSnapshot {
    let config = inner.cfg.lock().unwrap().clone();
    let target_id = workspace_id
        .map(str::to_string)
        .or_else(|| config.active_workspace.clone());
    match target_id {
        Some(id) => WorkspaceSnapshot {
            config,
            apps: decorated(inner, &id),
            sites: decorated_sites(inner, &id),
            launches: workspace_launches(inner, &id),
        },
        None => WorkspaceSnapshot {
            config,
            apps: Vec::new(),
            sites: Vec::new(),
            launches: Vec::new(),
        },
    }
}

async fn scan_workspace_dir(inner: &Arc<Inner>, workspace_id: &str) -> Result<Vec<OwlApp>, String> {
    let (root, suffix) = {
        let cfg = inner.cfg.lock().unwrap();
        let ws = cfg
            .get_workspace(workspace_id)
            .ok_or_else(|| format!("没有找到工作区 {workspace_id}"))?;
        (ws.root.clone(), cfg.domain_suffix.clone())
    };
    let root_path = PathBuf::from(&root);
    if !root_path.is_dir() {
        return Err(format!("目录不存在：{root}"));
    }

    let scan_path = root_path.clone();
    let (apps, sites) = tokio::task::spawn_blocking(move || {
        let apps = scan::scan_root(&scan_path, &suffix);
        let sites = scan::discover_sites(&scan_path, &apps);
        (apps, sites)
    })
    .await
    .map_err(|err| err.to_string())?;

    {
        let mut scanned = inner.scanned.lock().unwrap();
        scanned.insert(workspace_id.to_string(), ScannedWorkspace { apps, sites });
    }

    Ok(decorated(inner, workspace_id))
}

/// 发现列表按后端端口升序，未配置端口的排最后；同端口按标题稳定排序。
fn sort_by_port(apps: &mut [OwlApp]) {
    apps.sort_by(|a, b| match (a.backend_port, b.backend_port) {
        (Some(left), Some(right)) => left.cmp(&right).then_with(|| a.title.cmp(&b.title)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.title.cmp(&b.title),
    });
}

fn annotate(apps: &mut [OwlApp]) {
    let mut by_port: HashMap<u16, Vec<String>> = HashMap::new();
    for app in apps.iter() {
        if let Some(port) = app.backend_port {
            by_port.entry(port).or_default().push(app.title.clone());
        }
    }

    for app in apps.iter_mut() {
        if let Some(port) = app.backend_port {
            if let Some(others) = by_port.get(&port) {
                let conflicts: Vec<String> = others
                    .iter()
                    .filter(|title| **title != app.title)
                    .cloned()
                    .collect();
                if !conflicts.is_empty() {
                    app.warnings.push(format!(
                        "后端端口 {port} 与 {} 相同，同时启动会互相占用：点「改端口」换一个",
                        conflicts.join("、")
                    ));
                }
            }
        }
        if app.fronts.is_empty() {
            app.warnings.push(
                "没有发现可启动的前端：frontend/* 需要 package.json 且带 dev 脚本".to_string(),
            );
        }
    }
}

#[tauri::command]
pub async fn scan_apps(
    state: State<'_, AppState>,
    workspace_id: Option<String>,
    root: Option<String>,
) -> Result<Vec<OwlApp>, String> {
    let inner = state.inner.clone();
    let trimmed_root = root.filter(|value| !value.trim().is_empty());

    if let Some(root_value) = trimmed_root {
        let root_path = PathBuf::from(&root_value);
        if !root_path.is_dir() {
            return Err(format!("目录不存在：{root_value}"));
        }
        let resolved_id = resolve_workspace_id(&inner, workspace_id);
        let target_id = match resolved_id {
            Some(id) => {
                let mut cfg = inner.cfg.lock().unwrap();
                if let Some(ws) = cfg.get_workspace_mut(&id) {
                    ws.root = root_path.to_string_lossy().into_owned();
                    ws.name = config::folder_display_name(&root_path);
                }
                let snapshot = cfg.clone();
                drop(cfg);
                config::save(&inner.state_dir, &snapshot)?;
                id
            }
            None => {
                let mut cfg = inner.cfg.lock().unwrap();
                let id = config::next_workspace_id(&cfg.workspaces);
                cfg.workspaces.push(WorkspaceConfig {
                    id: id.clone(),
                    name: config::folder_display_name(&root_path),
                    root: root_path.to_string_lossy().into_owned(),
                    ..WorkspaceConfig::default()
                });
                cfg.active_workspace = Some(id.clone());
                let snapshot = cfg.clone();
                drop(cfg);
                config::save(&inner.state_dir, &snapshot)?;
                id
            }
        };
        return scan_workspace_dir(&inner, &target_id).await;
    }

    let id = require_workspace_id(&inner, workspace_id)?;
    scan_workspace_dir(&inner, &id).await
}

#[tauri::command]
pub async fn open_workspace(
    state: State<'_, AppState>,
    root: String,
) -> Result<WorkspaceSnapshot, String> {
    let trimmed = root.trim().to_string();
    if trimmed.is_empty() {
        return Err("请选择一个有效的目录".to_string());
    }
    let root_path = PathBuf::from(&trimmed);
    if !root_path.is_dir() {
        return Err(format!("目录不存在：{trimmed}"));
    }

    let inner = state.inner.clone();
    let id = {
        let mut cfg = inner.cfg.lock().unwrap();
        let existing_id = cfg
            .workspaces
            .iter()
            .find(|ws| config::same_dir(&ws.root, &trimmed))
            .map(|ws| ws.id.clone());

        let target_id = match existing_id {
            Some(id) => id,
            None => {
                let id = config::next_workspace_id(&cfg.workspaces);
                cfg.workspaces.push(WorkspaceConfig {
                    id: id.clone(),
                    name: config::folder_display_name(&root_path),
                    root: root_path.to_string_lossy().into_owned(),
                    ..WorkspaceConfig::default()
                });
                id
            }
        };
        cfg.active_workspace = Some(target_id.clone());
        let snapshot = cfg.clone();
        drop(cfg);
        config::save(&inner.state_dir, &snapshot)?;
        target_id
    };

    scan_workspace_dir(&inner, &id).await?;
    Ok(build_snapshot(&inner, Some(&id)))
}

#[tauri::command]
pub async fn switch_workspace(
    state: State<'_, AppState>,
    workspace_id: String,
) -> Result<WorkspaceSnapshot, String> {
    let inner = state.inner.clone();
    {
        let mut cfg = inner.cfg.lock().unwrap();
        if !cfg.workspaces.iter().any(|ws| ws.id == workspace_id) {
            return Err(format!("工作区 {workspace_id} 不存在"));
        }
        if cfg.active_workspace.as_deref() != Some(workspace_id.as_str()) {
            cfg.active_workspace = Some(workspace_id.clone());
            let snapshot = cfg.clone();
            drop(cfg);
            config::save(&inner.state_dir, &snapshot)?;
        }
    }

    let already_scanned = inner.scanned.lock().unwrap().contains_key(&workspace_id);
    if !already_scanned {
        scan_workspace_dir(&inner, &workspace_id).await?;
    }

    Ok(build_snapshot(&inner, Some(&workspace_id)))
}

#[tauri::command]
pub async fn close_workspace(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace_id: String,
    stop_running: Option<bool>,
) -> Result<WorkspaceSnapshot, String> {
    let inner = state.inner.clone();
    if stop_running.unwrap_or(true) {
        process::stop_workspace(inner.clone(), app, &workspace_id).await;
    }

    let next_active = {
        let mut cfg = inner.cfg.lock().unwrap();
        let Some(pos) = cfg.workspaces.iter().position(|ws| ws.id == workspace_id) else {
            return Err(format!("工作区 {workspace_id} 不存在"));
        };
        cfg.workspaces.remove(pos);
        if cfg.active_workspace.as_deref() == Some(workspace_id.as_str()) {
            let fallback = cfg
                .workspaces
                .get(pos)
                .or_else(|| pos.checked_sub(1).and_then(|idx| cfg.workspaces.get(idx)))
                .map(|ws| ws.id.clone());
            cfg.active_workspace = fallback;
        }
        let next_active = cfg.active_workspace.clone();
        let snapshot = cfg.clone();
        drop(cfg);
        config::save(&inner.state_dir, &snapshot)?;
        next_active
    };

    inner.scanned.lock().unwrap().remove(&workspace_id);

    if let Some(ref id) = next_active {
        let already_scanned = inner.scanned.lock().unwrap().contains_key(id);
        if !already_scanned {
            let _ = scan_workspace_dir(&inner, id).await;
        }
    }

    Ok(build_snapshot(&inner, next_active.as_deref()))
}

#[tauri::command]
pub fn get_config(state: State<'_, AppState>) -> LauncherConfig {
    state.inner.cfg.lock().unwrap().clone()
}

#[tauri::command]
pub fn save_config(
    state: State<'_, AppState>,
    config: LauncherConfig,
) -> Result<Vec<OwlApp>, String> {
    let inner = state.inner.clone();
    let active_id = {
        let mut current = inner.cfg.lock().unwrap();
        let mut next = config;
        config::normalize_and_migrate(&mut next);
        let suffix = next.domain_suffix.clone();
        for ws in &mut next.workspaces {
            let mut seen = HashSet::new();
            ws.apps
                .retain(|id| !id.trim().is_empty() && seen.insert(id.clone()));
            ws.domains
                .retain(|_, domain| scan::is_safe_domain(domain, &suffix));
            ws.site_links.retain(|site, _| !site.trim().is_empty());
            ws.targets
                .retain(|key, value| !key.trim().is_empty() && !value.is_default());
        }
        let active_id = next.active_workspace.clone();
        *current = next;
        let snapshot = current.clone();
        drop(current);
        config::save(&inner.state_dir, &snapshot)?;
        active_id
    };
    Ok(active_id
        .as_deref()
        .map(|id| decorated(&inner, id))
        .unwrap_or_default())
}

#[tauri::command]
pub fn apps(state: State<'_, AppState>, workspace_id: Option<String>) -> Vec<OwlApp> {
    let inner = state.inner.clone();
    resolve_workspace_id(&inner, workspace_id)
        .map(|id| decorated(&inner, &id))
        .unwrap_or_default()
}

/// 已发现但未挂到任何应用的站点，供界面手动关联。
#[tauri::command]
pub fn sites(state: State<'_, AppState>, workspace_id: Option<String>) -> Vec<SiteInfo> {
    let inner = state.inner.clone();
    resolve_workspace_id(&inner, workspace_id)
        .map(|id| decorated_sites(&inner, &id))
        .unwrap_or_default()
}

/// 设置站点跟随的应用。`app_id` 为 `None` 时恢复自动匹配，空字符串表示明确不跟随。
#[tauri::command]
pub fn set_site_link(
    state: State<'_, AppState>,
    workspace_id: Option<String>,
    site_id: String,
    app_id: Option<String>,
) -> Result<Vec<OwlApp>, String> {
    let inner = state.inner.clone();
    let ws_id = require_workspace_id(&inner, workspace_id)?;
    let chosen = app_id.map(|value| value.trim().to_string());
    if let Some(target) = chosen.as_ref().filter(|value| !value.is_empty()) {
        let exists = inner
            .scanned
            .lock()
            .unwrap()
            .get(&ws_id)
            .map(|item| item.apps.iter().any(|app| app.id == *target))
            .unwrap_or(false);
        if !exists {
            return Err(format!("没有找到应用 {target}"));
        }
    }

    {
        let mut cfg = inner.cfg.lock().unwrap();
        let ws = cfg
            .get_workspace_mut(&ws_id)
            .ok_or_else(|| format!("没有找到工作区 {ws_id}"))?;
        match chosen {
            None => {
                ws.site_links.remove(&site_id);
            }
            Some(value) => {
                ws.site_links.insert(site_id, value);
            }
        }
        let snapshot = cfg.clone();
        drop(cfg);
        config::save(&inner.state_dir, &snapshot)?;
    }

    Ok(decorated(&inner, &ws_id))
}

#[tauri::command]
pub fn set_domain(
    state: State<'_, AppState>,
    workspace_id: Option<String>,
    key: String,
    domain: String,
) -> Result<Vec<OwlApp>, String> {
    let inner = state.inner.clone();
    let ws_id = require_workspace_id(&inner, workspace_id)?;
    let trimmed = domain.trim().to_ascii_lowercase();
    {
        let mut cfg = inner.cfg.lock().unwrap();
        let suffix = cfg.domain_suffix.clone();
        let ws = cfg
            .get_workspace_mut(&ws_id)
            .ok_or_else(|| format!("没有找到工作区 {ws_id}"))?;
        if trimmed.is_empty() {
            ws.domains.remove(&key);
        } else {
            if !scan::is_safe_domain(&trimmed, &suffix) {
                return Err(format!(
                    "域名必须以 {suffix} 结尾，且只含小写字母、数字、- 和 ."
                ));
            }
            ws.domains.insert(key, trimmed);
        }
        let snapshot = cfg.clone();
        drop(cfg);
        config::save(&inner.state_dir, &snapshot)?;
    }
    Ok(decorated(&inner, &ws_id))
}

#[tauri::command]
pub async fn start_app(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace_id: Option<String>,
    app_id: String,
) -> Result<(), String> {
    let inner = state.inner.clone();
    let ws_id = require_workspace_id(&inner, workspace_id)?;
    let target = decorated(&inner, &ws_id)
        .into_iter()
        .find(|item| item.id == app_id)
        .ok_or_else(|| format!("没有找到应用 {app_id}，请先重新扫描"))?;
    process::start_app(inner, app, ws_id, target).await;
    Ok(())
}

#[tauri::command]
pub async fn start_workspace(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace_id: Option<String>,
) -> Result<usize, String> {
    let inner = state.inner.clone();
    let ws_id = require_workspace_id(&inner, workspace_id)?;
    let selected = {
        let cfg = inner.cfg.lock().unwrap();
        cfg.get_workspace(&ws_id)
            .map(|ws| ws.apps.clone())
            .unwrap_or_default()
    };
    let all = decorated(&inner, &ws_id);
    let mut started = 0usize;
    for id in selected {
        if let Some(target) = all.iter().find(|item| item.id == id).cloned() {
            process::start_app(inner.clone(), app.clone(), ws_id.clone(), target).await;
            started += 1;
        }
    }
    Ok(started)
}

#[tauri::command]
pub async fn stop_workspace(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace_id: Option<String>,
) -> Result<(), String> {
    let inner = state.inner.clone();
    let ws_id = require_workspace_id(&inner, workspace_id)?;
    process::stop_workspace(inner, app, &ws_id).await;
    Ok(())
}

#[tauri::command]
pub async fn stop_app(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace_id: Option<String>,
    app_id: String,
) -> Result<(), String> {
    let inner = state.inner.clone();
    let ws_id = require_workspace_id(&inner, workspace_id)?;
    process::stop_app(inner, app, &ws_id, &app_id).await;
    Ok(())
}

/// 重启单个应用：停掉该应用的全部入口后重新拉起，不影响工作空间里的其他应用。
#[tauri::command]
pub async fn restart_app(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace_id: Option<String>,
    app_id: String,
) -> Result<(), String> {
    let inner = state.inner.clone();
    let ws_id = require_workspace_id(&inner, workspace_id)?;
    let target = decorated(&inner, &ws_id)
        .into_iter()
        .find(|item| item.id == app_id)
        .ok_or_else(|| format!("没有找到应用 {app_id}，请先重新扫描"))?;
    process::restart_app(inner, app, ws_id, target).await;
    Ok(())
}

/// 按全局运行时 key（`{workspace_id}::{app_id}::backend` 等）取回启动参数。
fn find_target(inner: &Arc<Inner>, key: &str) -> Result<process::StartSpec, String> {
    let (ws_id, target_key) = process::split_runtime_key(key)
        .ok_or_else(|| "入口标识格式不正确，请先重新扫描工作区".to_string())?;
    let app_id = target_key.split("::").next().unwrap_or_default();
    let app = decorated(inner, ws_id)
        .into_iter()
        .find(|item| item.id == app_id)
        .ok_or_else(|| "这个应用已经不在工作区里，请先重新扫描".to_string())?;
    let overrides = {
        let cfg = inner.cfg.lock().unwrap();
        cfg.get_workspace(ws_id)
            .map(|ws| ws.targets.clone())
            .unwrap_or_default()
    };
    process::app_specs(ws_id, &app, &overrides)
        .into_iter()
        .find(|spec| spec.key == key)
        .ok_or_else(|| "这个服务入口已经不存在，请先重新扫描工作区".to_string())
}

/// 环境变量名只允许字母、数字与下划线，且不能以数字开头。
fn is_env_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|ch: char| ch.is_ascii_digit())
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// 和扫描出来的默认启动方式一模一样（例如界面上原样保存 `go run .`）时不必落盘，
/// 否则只是把默认值钉死成覆盖，之后扫描到的默认变化反而跟不上了。
fn is_scanned_default(spec: &process::StartSpec, overrides: &TargetOverrides) -> bool {
    let (command, args) = process::default_invocation_parts(spec);
    overrides.env.is_empty()
        && overrides.command.as_deref() == Some(command.as_str())
        && overrides.args == args
}

/// 归一化启动覆盖：去空白、环境变量名转大写并校验。
fn normalize_overrides(mut overrides: TargetOverrides) -> Result<TargetOverrides, String> {
    overrides.command = overrides
        .command
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    overrides.args = overrides
        .args
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect();

    let mut env = BTreeMap::new();
    for (name, value) in overrides.env {
        let name = name.trim().to_ascii_uppercase();
        if !is_env_name(&name) {
            return Err(format!(
                "环境变量名「{name}」不合法：只能用字母、数字和下划线，且不能以数字开头"
            ));
        }
        env.insert(name, value.trim().to_string());
    }
    overrides.env = env;

    if overrides.command.is_none() && !overrides.args.is_empty() {
        return Err("填写启动参数前先指定命令，否则默认启动方式用不到这些参数".to_string());
    }

    Ok(overrides)
}

/// 保存单个入口的启动覆盖：命令、参数与环境变量，下次启动时生效。
#[tauri::command]
pub fn set_target_overrides(
    state: State<'_, AppState>,
    workspace_id: Option<String>,
    key: String,
    overrides: TargetOverrides,
) -> Result<LauncherConfig, String> {
    let inner = state.inner.clone();
    let ws_id = require_workspace_id(&inner, workspace_id)?;
    let overrides = normalize_overrides(overrides)?;
    let runtime_key = process::runtime_key(&ws_id, &key);
    // 先确认入口存在，避免给拼错的 key 留一条永远用不上的配置。
    let spec = find_target(&inner, &runtime_key)?;

    let snapshot = {
        let mut cfg = inner.cfg.lock().unwrap();
        let ws = cfg
            .get_workspace_mut(&ws_id)
            .ok_or_else(|| format!("没有找到工作区 {ws_id}"))?;
        if overrides.is_default() || is_scanned_default(&spec, &overrides) {
            ws.targets.remove(&key);
        } else {
            ws.targets.insert(key, overrides);
        }
        cfg.clone()
    };
    config::save(&inner.state_dir, &snapshot)?;

    Ok(snapshot)
}

/// 所有入口当前的启动方式：界面回显现在会执行的命令、参数与环境变量，
/// 同时给出扫描得到的默认值，供「恢复默认」使用。
#[tauri::command]
pub fn target_launches(
    state: State<'_, AppState>,
    workspace_id: Option<String>,
) -> Vec<TargetLaunch> {
    let inner = state.inner.clone();
    resolve_workspace_id(&inner, workspace_id)
        .map(|id| workspace_launches(&inner, &id))
        .unwrap_or_default()
}

/// 启动单个入口：后端或某一个前端，不影响同一应用的其他入口。
#[tauri::command]
pub async fn start_target(
    app: AppHandle,
    state: State<'_, AppState>,
    key: String,
) -> Result<(), String> {
    let inner = state.inner.clone();
    let spec = find_target(&inner, &key)?;
    process::start_target(inner, app, spec).await;
    Ok(())
}

#[tauri::command]
pub async fn stop_target(
    app: AppHandle,
    state: State<'_, AppState>,
    key: String,
) -> Result<(), String> {
    process::stop_target(state.inner.clone(), app, &key).await;
    Ok(())
}

#[tauri::command]
pub async fn restart_target(
    app: AppHandle,
    state: State<'_, AppState>,
    key: String,
) -> Result<(), String> {
    let inner = state.inner.clone();
    let spec = find_target(&inner, &key)?;
    process::restart_target(inner, app, spec).await;
    Ok(())
}

#[tauri::command]
pub async fn stop_all(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    process::stop_all(state.inner.clone(), app).await;
    Ok(())
}

#[tauri::command]
pub fn get_statuses(state: State<'_, AppState>) -> Vec<ProcStatus> {
    process::statuses(&state.inner)
}

/// 修改应用后端的 `server.port`，直接写回 `conf/router.yaml`，再重新扫描让界面与下次启动一致。
#[tauri::command]
pub fn set_backend_port(
    state: State<'_, AppState>,
    workspace_id: Option<String>,
    app_id: String,
    port: u16,
) -> Result<Vec<OwlApp>, String> {
    if port < 1024 {
        return Err("端口需要不小于 1024，1024 以下是系统保留端口".to_string());
    }

    let inner = state.inner.clone();
    let ws_id = require_workspace_id(&inner, workspace_id)?;
    let (dir, title) = {
        let scanned = inner.scanned.lock().unwrap();
        let apps = scanned
            .get(&ws_id)
            .map(|item| item.apps.as_slice())
            .unwrap_or(&[]);
        let app = apps
            .iter()
            .find(|app| app.id == app_id)
            .ok_or_else(|| format!("没有找到应用 {app_id}，请先重新扫描"))?;
        if let Some(other) = apps
            .iter()
            .find(|app| app.id != app_id && app.backend_port == Some(port))
        {
            return Err(format!(
                "端口 {port} 已被「{}」占用：先给它换一个端口，再改「{}」",
                other.title, app.title
            ));
        }
        (PathBuf::from(&app.dir), app.title.clone())
    };
    let _ = title;

    scan::write_server_port(&dir, port)?;
    rescan_workspace(&inner, &ws_id)?;

    Ok(decorated(&inner, &ws_id))
}

/// 重新扫描指定工作区，用当前配置（含域名后缀）刷新应用与站点。
fn rescan_workspace(inner: &Arc<Inner>, workspace_id: &str) -> Result<(), String> {
    let (root, suffix) = {
        let cfg = inner.cfg.lock().unwrap();
        let Some(ws) = cfg.get_workspace(workspace_id) else {
            return Ok(());
        };
        (ws.root.clone(), cfg.domain_suffix.clone())
    };
    let root_path = Path::new(&root);
    if !root_path.is_dir() {
        return Ok(());
    }
    let apps = scan::scan_root(root_path, &suffix);
    let sites = scan::discover_sites(root_path, &apps);

    inner
        .scanned
        .lock()
        .unwrap()
        .insert(workspace_id.to_string(), ScannedWorkspace { apps, sites });
    Ok(())
}

/// 切换本机调试域名后缀。所有工作区已有的域名覆盖按旧后缀换成新后缀，避免留下指不到的域名。
#[tauri::command]
pub async fn set_domain_suffix(
    app: AppHandle,
    state: State<'_, AppState>,
    suffix: String,
) -> Result<Vec<OwlApp>, String> {
    let inner = state.inner.clone();
    let Some(next) = scan::normalize_suffix(&suffix) else {
        return Err("后缀只能含小写字母、数字、点和连字符，例如 .bitlabs.test".to_string());
    };

    let (active_id, scanned_ids) = {
        let mut cfg = inner.cfg.lock().unwrap();
        let previous = cfg.domain_suffix.clone();
        if previous == next {
            let active = cfg.active_workspace.clone();
            drop(cfg);
            return Ok(active
                .as_deref()
                .map(|id| decorated(&inner, id))
                .unwrap_or_default());
        }
        if !previous.is_empty() {
            for ws in &mut cfg.workspaces {
                for value in ws.domains.values_mut() {
                    if let Some(base) = value.strip_suffix(previous.as_str()) {
                        *value = format!("{base}{next}");
                    }
                }
            }
        }
        cfg.domain_suffix = next;
        let active = cfg.active_workspace.clone();
        let snapshot = cfg.clone();
        drop(cfg);
        config::save(&inner.state_dir, &snapshot)?;
        let ids: Vec<String> = inner.scanned.lock().unwrap().keys().cloned().collect();
        (active, ids)
    };

    if let Err(err) = gateway::regenerate_static(&inner) {
        return Err(format!("后缀已保存，但重写网关静态文件失败：{err}"));
    }
    for id in scanned_ids {
        let _ = rescan_workspace(&inner, &id);
    }

    // 后缀变了，旧的动态路由全部失效：直接重建并热更新，不用重启 Caddy。
    let status = gateway::sync(inner.clone(), app, true).await;
    if let Some(message) = status.message {
        return Err(format!("后缀已保存，但网关没有完全跟上：{message}"));
    }

    Ok(active_id
        .as_deref()
        .map(|id| decorated(&inner, id))
        .unwrap_or_default())
}

#[tauri::command]
pub fn get_logs(state: State<'_, AppState>, key: String) -> Vec<LogLine> {
    process::logs(&state.inner, &key)
}

#[tauri::command]
pub fn clear_logs(state: State<'_, AppState>, key: String) {
    process::clear_logs(&state.inner, &key);
}

#[tauri::command]
pub fn open_url(url: String) -> Result<(), String> {
    let trimmed = url.trim();
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err("只支持 http/https 地址".to_string());
    }
    let mut command = background::command("cmd");
    command
        .args(["/C", "start", "", trimmed])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.spawn().map(|_| ()).map_err(|err| err.to_string())
}

#[tauri::command]
pub async fn pick_directory(app: AppHandle) -> Option<String> {
    app.dialog()
        .file()
        .set_title("选择 owl 应用所在目录")
        .blocking_pick_folder()
        .and_then(|path| path.into_path().ok())
        .map(|path| path.to_string_lossy().into_owned())
}

#[tauri::command]
pub async fn gateway_status(state: State<'_, AppState>) -> Result<GatewayStatus, String> {
    Ok(gateway::status(state.inner.clone()).await)
}

#[tauri::command]
pub async fn authorize_gateway_hosts(state: State<'_, AppState>) -> Result<String, String> {
    let inner = state.inner.clone();
    tokio::task::spawn_blocking(move || gateway::authorize_hosts(&inner))
        .await
        .map_err(|err| err.to_string())?
}

#[tauri::command]
pub async fn sync_gateway(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<GatewayStatus, String> {
    Ok(gateway::sync(state.inner.clone(), app, true).await)
}

#[tauri::command]
pub async fn install_gateway(state: State<'_, AppState>) -> Result<String, String> {
    let inner = state.inner.clone();
    tokio::task::spawn_blocking(move || gateway::install(&inner))
        .await
        .map_err(|err| err.to_string())?
}

#[tauri::command]
pub async fn apply_gateway(state: State<'_, AppState>) -> Result<String, String> {
    let inner = state.inner.clone();
    tokio::task::spawn_blocking(move || gateway::apply(&inner))
        .await
        .map_err(|err| err.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 环境变量名统一转大写，值两端的空白去掉，命令与参数也去空白。
    #[test]
    fn normalizes_overrides_for_saving() {
        let mut env = BTreeMap::new();
        env.insert(
            " nuxt_api_origin ".to_string(),
            " http://127.0.0.1:8003 ".to_string(),
        );
        let normalized = normalize_overrides(TargetOverrides {
            command: Some("  pnpm  ".to_string()),
            args: vec!["  dev  ".to_string(), "   ".to_string()],
            env,
        })
        .expect("合法输入应当通过");

        assert_eq!(normalized.command.as_deref(), Some("pnpm"));
        assert_eq!(normalized.args, vec!["dev"]);
        assert_eq!(
            normalized.env.get("NUXT_API_ORIGIN").map(String::as_str),
            Some("http://127.0.0.1:8003")
        );
    }

    /// 非法环境变量名与「只有参数没有命令」都要给出可读的拒绝原因。
    #[test]
    fn rejects_invalid_env_name_and_orphan_args() {
        let mut env = BTreeMap::new();
        env.insert("1BAD".to_string(), "x".to_string());
        let error = normalize_overrides(TargetOverrides {
            env,
            ..TargetOverrides::default()
        })
        .expect_err("数字开头的环境变量名应被拒绝");
        assert!(error.contains("1BAD"), "错误信息要带上出错的名字：{error}");

        let error = normalize_overrides(TargetOverrides {
            args: vec!["--port".to_string()],
            ..TargetOverrides::default()
        })
        .expect_err("没有命令时参数无从生效");
        assert!(error.contains("指定命令"), "错误信息要说明怎么改：{error}");
    }

    /// 三个字段都清空代表恢复默认启动方式，保存时应被当成默认值删掉。
    #[test]
    fn empty_overrides_are_default() {
        let cleared = normalize_overrides(TargetOverrides {
            command: Some("   ".to_string()),
            args: Vec::new(),
            env: BTreeMap::new(),
        })
        .expect("空白命令按未填写处理");
        assert!(cleared.is_default());

        assert!(TargetOverrides::default().is_default());
    }

    /// 界面上原样保存默认值（`go run .`）不应变成一条覆盖，否则默认值以后变化跟不上了。
    #[test]
    fn saving_scanned_default_is_treated_as_default() {
        let spec = process::StartSpec {
            key: "ws-1::demo::backend".to_string(),
            workspace_id: "ws-1".to_string(),
            target_key: "demo::backend".to_string(),
            app_id: "demo".to_string(),
            kind: "backend".to_string(),
            label: "Demo · 后端".to_string(),
            cwd: std::path::PathBuf::from("."),
            domain: None,
            target: process::Target::Backend { port: Some(8003) },
            overrides: TargetOverrides::default(),
        };

        let identical = TargetOverrides {
            command: Some("go".to_string()),
            args: vec!["run".to_string(), ".".to_string()],
            env: BTreeMap::new(),
        };
        assert!(is_scanned_default(&spec, &identical));

        let different_args = TargetOverrides {
            args: vec!["run".to_string(), "-tags".to_string(), "dev".to_string()],
            ..identical.clone()
        };
        assert!(!is_scanned_default(&spec, &different_args));

        let with_env = TargetOverrides {
            env: BTreeMap::from([("GOFLAGS".to_string(), "-mod=mod".to_string())]),
            ..identical
        };
        assert!(!is_scanned_default(&spec, &with_env), "带环境变量必须保留覆盖");
    }
}
