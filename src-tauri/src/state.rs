use crate::models::{LauncherConfig, LogLine, OwlApp, ProcStatus, SiteInfo};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};

/// 每个进程保留的日志行数：够排查启动失败，又不会吃掉内存。
pub const LOG_LIMIT: usize = 2000;

pub struct ManagedProc {
    pub status: ProcStatus,
    /// 启动代次。重启会拉起新一代进程，旧进程的异步回调靠它判断自己是否已经过期。
    pub generation: u64,
}

#[derive(Clone, Default)]
pub struct ScannedWorkspace {
    pub apps: Vec<OwlApp>,
    pub sites: Vec<SiteInfo>,
}

/// 跨命令、跨后台任务共享的运行时状态。
pub struct Inner {
    pub cfg: Mutex<LauncherConfig>,
    /// 配置落盘目录；环境不允许写用户目录时会落在启动器运行目录里。
    pub state_dir: PathBuf,
    /// 本机网关脚本与动态路由所在目录（内置于 launcher）。
    pub dev_dir: PathBuf,
    /// 按工作区 id 缓存的扫描结果；展示与启动时再叠加各工作区的域名覆盖。
    pub scanned: Mutex<HashMap<String, ScannedWorkspace>>,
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
    pub fn new(cfg: LauncherConfig, state_dir: PathBuf, dev_dir: PathBuf) -> Self {
        Self {
            cfg: Mutex::new(cfg),
            state_dir,
            dev_dir,
            scanned: Mutex::new(HashMap::new()),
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
    pub fn new(cfg: LauncherConfig, state_dir: PathBuf, dev_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(Inner::new(cfg, state_dir, dev_dir)),
        }
    }
}
