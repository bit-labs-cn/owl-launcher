use crate::models::{LauncherConfig, WorkspaceConfig};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use tauri::Manager;

/// 启动器自己的落盘目录：优先用户配置目录，不可写时退回启动器内置 `dev/.run/owl-launcher`。
///
/// 有些环境（例如带沙箱/安全策略的机器）下，从工作区里执行的可执行文件无法写用户目录，
/// 这时候把工作空间与设置存放在启动器本地目录里，启动器仍然可用。
pub struct Paths {
    /// 配置、日志等持久状态。
    pub state_dir: PathBuf,
    /// WebView2 的缓存目录，必须在创建窗口前就存在。
    pub webview_dir: PathBuf,
    /// 本机网关脚本与动态路由目录（位于 launcher 内部或用户数据目录，不再依赖外部代码目录）。
    pub dev_dir: PathBuf,
}

pub fn resolve_paths(app: &tauri::AppHandle) -> Paths {
    let local = app.path().app_local_data_dir().ok();
    let roaming = app.path().app_data_dir().ok();
    let repo_dev = detect_repo_dev_dir();

    let state_dir = roaming
        .filter(|dir| ensure_dir(dir))
        .or_else(|| {
            repo_dev
                .as_ref()
                .map(|dev| dev.join(".run").join("owl-launcher"))
                .filter(|dir| ensure_dir(dir))
        })
        .or_else(|| local.clone().filter(|dir| ensure_dir(dir)))
        .unwrap_or_else(std::env::temp_dir);

    let webview_dir = local
        .filter(|dir| ensure_dir(dir))
        .unwrap_or_else(|| state_dir.join("webview"));
    let _ = ensure_dir(&webview_dir);

    let dev_dir = resolve_dev_dir(&state_dir, repo_dev);

    Paths {
        state_dir,
        webview_dir,
        dev_dir,
    }
}

fn resolve_dev_dir(state_dir: &Path, repo_dev: Option<PathBuf>) -> PathBuf {
    if let Some(explicit) = std::env::var_os("OWL_LAUNCHER_DEV_DIR") {
        let path = PathBuf::from(explicit);
        if ensure_dir(&path) {
            return path;
        }
    }

    if let Some(dev) = repo_dev {
        return dev;
    }

    let target = state_dir.join("dev");
    let _ = fs::create_dir_all(&target);
    target
}

/// 源码开发/本地打包运行模式下，从可执行文件或当前工作目录向上找 `owl-launcher/dev`。
pub fn detect_repo_dev_dir() -> Option<PathBuf> {
    let mut starts: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            starts.push(dir.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        starts.push(cwd);
    }

    for start in starts {
        for ancestor in start.ancestors() {
            let is_launcher = ancestor.join("src-tauri").join("Cargo.toml").is_file()
                && ancestor.join("package.json").is_file();
            if is_launcher {
                return Some(ancestor.join("dev"));
            }
        }
    }
    None
}

fn ensure_dir(path: &Path) -> bool {
    if fs::create_dir_all(path).is_err() {
        return false;
    }

    // 目录已存在时 create_dir_all 也会成功，必须实际写一次才知道能不能落盘。
    let probe = path.join(".owl-launcher-write-test");
    match fs::write(&probe, b"") {
        Ok(()) => {
            let _ = fs::remove_file(probe);
            true
        }
        Err(_) => false,
    }
}

pub fn config_path(state_dir: &Path) -> PathBuf {
    state_dir.join("config.json")
}

pub fn load(state_dir: &Path) -> LauncherConfig {
    let Ok(text) = fs::read_to_string(config_path(state_dir)) else {
        return default_config();
    };
    let mut cfg: LauncherConfig = serde_json::from_str(&text).unwrap_or_default();
    let migrated = normalize_and_migrate(&mut cfg);
    if migrated {
        let _ = save(state_dir, &cfg);
    }
    cfg
}

/// 将旧版单工作区配置迁移到 `workspaces` 列表，并校正 `active_workspace`。
pub fn normalize_and_migrate(cfg: &mut LauncherConfig) -> bool {
    let mut changed = false;

    if cfg.workspaces.is_empty() {
        if let Some(root) = cfg.root.take().filter(|value| !value.trim().is_empty()) {
            let id = next_workspace_id(&cfg.workspaces);
            let name = folder_display_name(Path::new(&root));
            cfg.workspaces.push(WorkspaceConfig {
                id: id.clone(),
                name,
                root,
                apps: std::mem::take(&mut cfg.workspace),
                domains: std::mem::take(&mut cfg.domains),
                site_links: std::mem::take(&mut cfg.site_links),
                targets: std::mem::take(&mut cfg.targets),
            });
            cfg.active_workspace = Some(id);
            changed = true;
        }
    }

    let mut seen_ids = HashSet::new();
    for ws in &mut cfg.workspaces {
        if ws.id.trim().is_empty() || ws.id.contains("::") || !seen_ids.insert(ws.id.clone()) {
            let next = next_id_not_in(&seen_ids);
            seen_ids.insert(next.clone());
            ws.id = next;
            changed = true;
        }
        if ws.name.trim().is_empty() {
            ws.name = folder_display_name(Path::new(&ws.root));
            changed = true;
        }
    }

    let active_valid = cfg
        .active_workspace
        .as_deref()
        .map(|id| cfg.workspaces.iter().any(|ws| ws.id == id))
        .unwrap_or(false);
    if !active_valid {
        let next = cfg.workspaces.first().map(|ws| ws.id.clone());
        if cfg.active_workspace != next {
            cfg.active_workspace = next;
            changed = true;
        }
    }

    changed
}

pub fn next_workspace_id(existing: &[WorkspaceConfig]) -> String {
    let used: HashSet<String> = existing.iter().map(|ws| ws.id.clone()).collect();
    next_id_not_in(&used)
}

fn next_id_not_in(used: &HashSet<String>) -> String {
    for index in 1usize.. {
        let candidate = format!("ws-{index}");
        if !used.contains(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

pub fn folder_display_name(path: &Path) -> String {
    path.file_name()
        .and_then(|value| value.to_str())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

pub fn same_dir(left: &str, right: &str) -> bool {
    let norm = |value: &str| -> PathBuf {
        fs::canonicalize(value).unwrap_or_else(|_| {
            PathBuf::from(value.trim().trim_end_matches(['\\', '/']))
        })
    };
    let a = norm(left);
    let b = norm(right);
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

pub fn save(state_dir: &Path, cfg: &LauncherConfig) -> Result<(), String> {
    let path = config_path(state_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let text = serde_json::to_string_pretty(cfg).map_err(|err| err.to_string())?;
    fs::write(&path, text).map_err(|err| err.to_string())
}

fn default_config() -> LauncherConfig {
    let mut cfg = LauncherConfig::default();
    if let Some(root) = detect_root() {
        let id = next_workspace_id(&cfg.workspaces);
        let name = folder_display_name(&root);
        cfg.workspaces.push(WorkspaceConfig {
            id: id.clone(),
            name,
            root: root.to_string_lossy().into_owned(),
            ..WorkspaceConfig::default()
        });
        cfg.active_workspace = Some(id);
    }
    cfg
}

/// 首次无配置时，从环境变量或可执行文件/当前目录向上尝试寻找常见项目根目录。
pub fn detect_root() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("OWL_WORKSPACE_ROOT") {
        let path = PathBuf::from(explicit);
        if path.is_dir() {
            return Some(path);
        }
    }

    let mut starts: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            starts.push(dir.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        starts.push(cwd);
    }

    for start in starts {
        for ancestor in start.ancestors() {
            if looks_like_workspace(ancestor) {
                return Some(ancestor.to_path_buf());
            }
        }
    }
    None
}

fn looks_like_workspace(path: &Path) -> bool {
    path.join("owl-ui").is_dir() && path.join("owl-launcher").is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_single_root_config() {
        let legacy = r#"{
            "root": "D:\\project\\bit-labs",
            "workspace": ["owl-admin", "quality-manage"],
            "domains": {"owl-admin::backend": "a.bitlabs.test"},
            "expose_api_domain": false,
            "stop_on_exit": true,
            "site_links": {"bit-labs-frontend/apps/sso-site": "owl-admin"},
            "domain_suffix": ".bitlabs.test",
            "targets": {
                "owl-admin::backend": {
                    "command": "air",
                    "args": [],
                    "env": {}
                }
            }
        }"#;

        let mut cfg: LauncherConfig = serde_json::from_str(legacy).unwrap();
        assert!(normalize_and_migrate(&mut cfg));
        assert_eq!(cfg.workspaces.len(), 1);
        assert_eq!(cfg.active_workspace.as_deref(), Some("ws-1"));
        let ws = &cfg.workspaces[0];
        assert_eq!(ws.name, "bit-labs");
        assert_eq!(ws.root, "D:\\project\\bit-labs");
        assert_eq!(ws.apps, vec!["owl-admin", "quality-manage"]);
        assert_eq!(
            ws.domains.get("owl-admin::backend").map(String::as_str),
            Some("a.bitlabs.test")
        );
        assert_eq!(
            ws.site_links
                .get("bit-labs-frontend/apps/sso-site")
                .map(String::as_str),
            Some("owl-admin")
        );
        assert_eq!(
            ws.targets
                .get("owl-admin::backend")
                .and_then(|item| item.command.as_deref()),
            Some("air")
        );
        assert!(!cfg.expose_api_domain);
    }
}
