use crate::models::{LauncherConfig, LogLine, OwlApp, ProcStatus, SiteInfo};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};

/// 每个进程保留的日志行数：够排查启动失败，又不会吃掉内存。
pub const LOG_LIMIT: usize = 2000;

pub struct ManagedProc {
    pub status: ProcStatus,
    /// 启动代次。重启会拉起新一代进程，旧进程的异步回调靠它判断自己是否已经过期。
    pub generation: u64,
}

/// 跨命令、跨后台任务共享的运行时状态。
pub struct Inner {
    pub cfg: Mutex<LauncherConfig>,
    /// 配置落盘目录；环境不允许写用户目录时会落在工作区里。
    pub state_dir: std::path::PathBuf,
    /// 扫描得到的原始结果；展示与启动时再叠加域名覆盖。
    pub apps: Mutex<Vec<OwlApp>>,
    /// 应用目录之外发现的用户端站点（Nuxt / Vite），按 API 端口或手动配置关联到应用。
    pub sites: Mutex<Vec<SiteInfo>>,
    pub procs: Mutex<HashMap<String, ManagedProc>>,
    pub logs: Mutex<HashMap<String, VecDeque<LogLine>>>,
    pub seq: AtomicU64,
    /// 入口启动代次计数，每个入口每次启动取一个新值。
    pub generation: AtomicU64,
    /// 网关同步串行化，避免并发写 Caddyfile。
    pub sync_lock: tokio::sync::Mutex<()>,
    /// 是否已有同步任务在排队，配合防抖使用。
    pub sync_pending: AtomicBool,
    pub last_fragment: Mutex<String>,
    pub gateway_message: Mutex<Option<String>>,
    pub shutting_down: AtomicBool,
}

impl Inner {
    pub fn new(cfg: LauncherConfig, state_dir: std::path::PathBuf) -> Self {
        Self {
            cfg: Mutex::new(cfg),
            state_dir,
            apps: Mutex::new(Vec::new()),
            sites: Mutex::new(Vec::new()),
            procs: Mutex::new(HashMap::new()),
            logs: Mutex::new(HashMap::new()),
            seq: AtomicU64::new(1),
            generation: AtomicU64::new(0),
            sync_lock: tokio::sync::Mutex::new(()),
            sync_pending: AtomicBool::new(false),
            last_fragment: Mutex::new(String::new()),
            gateway_message: Mutex::new(None),
            shutting_down: AtomicBool::new(false),
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub inner: Arc<Inner>,
}

impl AppState {
    pub fn new(cfg: LauncherConfig, state_dir: std::path::PathBuf) -> Self {
        Self {
            inner: Arc::new(Inner::new(cfg, state_dir)),
        }
    }
}
