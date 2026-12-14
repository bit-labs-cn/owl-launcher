use crate::models::LauncherConfig;
use std::fs;
use std::path::{Path, PathBuf};
use tauri::Manager;

/// 启动器自己的落盘目录：优先用户配置目录，不可写时退回工作区 `dev/.run/owl-launcher`。
///
/// 有些环境（例如带沙箱/安全策略的机器）下，从工作区里执行的可执行文件无法写用户目录，
/// 这时候把工作空间与设置存放在工作区里，启动器仍然可用。
pub struct Paths {
    /// 配置、日志等持久状态。
    pub state_dir: PathBuf,
    /// WebView2 的缓存目录，必须在创建窗口前就存在。
    pub webview_dir: PathBuf,
}

pub fn resolve_paths(app: &tauri::AppHandle) -> Paths {
    let local = app.path().app_local_data_dir().ok();
    let roaming = app.path().app_data_dir().ok();

    let state_dir = roaming
        .filter(|dir| ensure_dir(dir))
        .or_else(|| workspace_state_dir().filter(|dir| ensure_dir(dir)))
        .or_else(|| local.clone().filter(|dir| ensure_dir(dir)))
        .unwrap_or_else(std::env::temp_dir);

    let webview_dir = local
        .filter(|dir| ensure_dir(dir))
        .unwrap_or_else(|| state_dir.join("webview"));
    let _ = ensure_dir(&webview_dir);

    Paths {
        state_dir,
        webview_dir,
    }
}

/// 工作区根目录下的运行期目录，与 dev/.run 一致，不进版本库。
fn workspace_state_dir() -> Option<PathBuf> {
    let root = detect_root()?;
    Some(root.join("dev").join(".run").join("owl-launcher"))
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
    if cfg.root.is_none() {
        cfg.root = detect_root().map(|path| path.to_string_lossy().into_owned());
    }
    cfg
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
    LauncherConfig {
        root: detect_root().map(|path| path.to_string_lossy().into_owned()),
        ..LauncherConfig::default()
    }
}

/// 从可执行文件与当前目录向上找同时含 `owl-ui` 和 `dev` 的目录，当作工作区根。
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
    path.join("owl-ui").is_dir() && path.join("dev").is_dir()
}
