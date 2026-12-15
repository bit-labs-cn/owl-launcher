use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// 被启动进程的运行状态。UI 直接展示中文字样，不做二次翻译。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcState {
    /// 已拉起，尚未确认端口可用（go 编译、vite 启动）。
    Starting,
    /// 端口可访问，域名已绑定。
    Running,
    /// 端口已被本启动器之外的进程监听，只做域名绑定，不接管进程。
    External,
    /// 已停止。
    Stopped,
    /// 启动失败或进程异常退出。
    Failed,
}

impl ProcState {
    pub fn is_live(self) -> bool {
        matches!(self, ProcState::Starting | ProcState::Running | ProcState::External)
    }

    pub fn label(self) -> &'static str {
        match self {
            ProcState::Starting => "启动中",
            ProcState::Running => "运行中",
            ProcState::External => "外部运行",
            ProcState::Stopped => "已停止",
            ProcState::Failed => "失败",
        }
    }
}

/// 一个应用下的一个前端入口（admin / web / app / site ...）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrontendTarget {
    /// 相对应用的稳定标识：admin、web、app，或 `frontend` 直接作为前端时的 `root`。
    pub key: String,
    /// 展示用角色名：管理端 / 前台 / 站点。
    pub role: String,
    pub dir: String,
    pub rel_dir: String,
    pub title: String,
    /// `.env` 里的 `VITE_APP_SYSTEM`，缺省回退应用目录名。
    pub system: String,
    /// `.env` 里的 `VITE_PORT`，只是探测起点，实际端口由 dev server 决定。
    pub port_hint: u16,
    pub domain: String,
    /// 来自应用目录之外的用户端站点（例如 `bit-labs-frontend/apps/forum-site`）。
    pub external: bool,
}

/// 工作区里发现的一个可独立运行的 C 端前端站点，与 owl 后端按 API 端口关联。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SiteInfo {
    /// 相对扫描根目录的稳定标识，例如 `bit-labs-frontend/apps/forum-site`。
    pub id: String,
    /// 目录名，决定默认域名前缀。
    pub name: String,
    pub title: String,
    pub dir: String,
    pub rel_dir: String,
    /// 从 dev 脚本或框架配置里读到的 dev server 端口；读不到时启动后由日志探测。
    pub port: Option<u16>,
    /// 站点代理或 `.env` 指向的后端端口，用来和后端的 `server.port` 对上。
    pub api_ports: Vec<u16>,
    /// 实际跟随的应用；`None` 表示独立启动或不启动。
    #[serde(default)]
    pub attached_app: Option<String>,
    /// 关联是否来自手动配置；`false` 表示按 API 端口自动匹配。
    #[serde(default)]
    pub linked_manually: bool,
}

/// 一个 owl 应用：Go 后端 + 0..n 个前端入口。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OwlApp {
    /// 目录名，作为工作空间里的稳定标识。
    pub id: String,
    /// `conf/app.yaml` 的 app-name，缺省回退目录名。
    pub name: String,
    /// 展示标题，取管理端 `VITE_APP_TITLE`。
    pub title: String,
    pub dir: String,
    pub rel_dir: String,
    pub has_backend: bool,
    pub backend_port: Option<u16>,
    pub backend_domain: String,
    pub fronts: Vec<FrontendTarget>,
    pub warnings: Vec<String>,
}

/// 一个可在界面上直接点开的入口：后端或某个前端。
#[derive(Clone, Debug, Serialize)]
pub struct ProcStatus {
    /// 全局唯一运行时键：`{workspace_id}::{app_id}::backend` 或 `{workspace_id}::{app_id}::front::{key}`。
    pub key: String,
    /// 所属工作区 id。
    pub workspace_id: String,
    /// 工作区内入口键：`{app_id}::backend` 或 `{app_id}::front::{key}`。
    pub target_key: String,
    pub app_id: String,
    /// backend / frontend。
    pub kind: String,
    /// 给人看的名字，例如「质量管理 · 后端」「质量管理 · 管理端」。
    pub label: String,
    pub state: ProcState,
    pub state_text: String,
    pub port: Option<u16>,
    pub domain: Option<String>,
    /// 具体说明：编译中、等待 dev server 端口、退出码等。
    pub detail: String,
    pub pid: Option<u32>,
    pub started_at: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct LogLine {
    pub seq: u64,
    pub stream: String,
    pub text: String,
}

/// 单个入口的启动覆盖：命令、参数与环境变量。
///
/// 三个字段都为空时代表「按默认方式启动」——后端 `go run .`，前端 `pnpm dev`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetOverrides {
    /// 可执行文件；相对路径按入口的工作目录解析。为空时用默认命令。
    #[serde(default)]
    pub command: Option<String>,
    /// 传给命令的参数。只有设置了 `command` 才生效，空列表表示不带参数。
    #[serde(default)]
    pub args: Vec<String>,
    /// 追加到进程的环境变量，键按大写保存。
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl TargetOverrides {
    /// 是否等于默认启动方式，用来决定要不要把这条覆盖写进配置。
    pub fn is_default(&self) -> bool {
        self.command.is_none() && self.args.is_empty() && self.env.is_empty()
    }
}

/// 一个入口当前的启动方式：界面回显「现在会怎么启动」以及「恢复默认」的目标值。
#[derive(Clone, Debug, Serialize)]
pub struct TargetLaunch {
    /// 全局唯一运行时键：`{workspace_id}::{app_id}::backend` 等。
    pub key: String,
    /// 工作区内入口键：`{app_id}::backend` 等，与 `WorkspaceConfig.targets` 一致。
    pub target_key: String,
    /// 界面可编辑的命令：用户填过就是用户值，没填就是扫描得到的默认命令。
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// 扫描得到的默认启动方式，「恢复默认」回到这里。
    pub default_command: String,
    pub default_args: Vec<String>,
    /// 真正会被执行的命令行，含解析出的可执行文件完整路径。
    pub resolved: String,
    /// 默认命令是否可用；false 时 `resolved` 是找不到可执行文件的原因。
    pub ready: bool,
    /// 是否已经偏离默认启动方式。
    pub custom: bool,
}

/// 单个代码目录对应的工作区标签页配置。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceConfig {
    /// 稳定标识（例如 `ws-1`），不包含 `::`，用于区分多个工作区标签页。
    pub id: String,
    /// 展示在标签页上的名称，默认取目录名。
    pub name: String,
    /// 工作区扫描根目录。
    pub root: String,
    /// 工作空间中的应用，元素是应用 id。
    #[serde(default)]
    pub apps: Vec<String>,
    /// 域名覆盖，键为 `{app_id}::backend` / `{app_id}::front::{key}`。
    #[serde(default)]
    pub domains: HashMap<String, String>,
    /// 用户端站点的手动关联：站点相对路径 → 应用 id。空字符串表示明确不跟随。
    #[serde(default)]
    pub site_links: HashMap<String, String>,
    /// 单入口启动覆盖，键为 `{app_id}::backend` 等。
    #[serde(default)]
    pub targets: HashMap<String, TargetOverrides>,
}

/// 切换/打开/关闭工作区后返回给前端的完整快照，保证配置与扫描结果同步。
#[derive(Clone, Debug, Serialize)]
pub struct WorkspaceSnapshot {
    pub config: LauncherConfig,
    pub apps: Vec<OwlApp>,
    pub sites: Vec<SiteInfo>,
    pub launches: Vec<TargetLaunch>,
}

/// 落盘配置：多工作区标签页与全局开关。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LauncherConfig {
    /// 已打开的工作区标签页列表。
    #[serde(default)]
    pub workspaces: Vec<WorkspaceConfig>,
    /// 当前激活的工作区 id。
    #[serde(default)]
    pub active_workspace: Option<String>,
    /// 旧版单工作区字段，仅用于老配置迁移，落盘时不再写出。
    #[serde(default, skip_serializing)]
    pub root: Option<String>,
    #[serde(default, skip_serializing)]
    pub workspace: Vec<String>,
    #[serde(default, skip_serializing)]
    pub domains: HashMap<String, String>,
    #[serde(default, skip_serializing)]
    pub site_links: HashMap<String, String>,
    #[serde(default, skip_serializing)]
    pub targets: HashMap<String, TargetOverrides>,
    /// 是否为后端额外分配 `<base>-api` 域名，方便直接调接口。
    #[serde(default = "default_true")]
    pub expose_api_domain: bool,
    /// 关闭窗口时是否停止本启动器拉起的进程并清空动态路由。
    #[serde(default = "default_true")]
    pub stop_on_exit: bool,
    /// 本机调试域名后缀（带前导点），例如 `.bitlabs.test`、`.dev.bit-labs.cn`。
    #[serde(default = "default_suffix")]
    pub domain_suffix: String,
}

fn default_true() -> bool {
    true
}

/// 默认后缀：`.test` 是 RFC 2606 保留域，安全但不能登记到 Google 等外部 OAuth 控制台。
pub fn default_suffix() -> String {
    ".bitlabs.test".to_string()
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            workspaces: Vec::new(),
            active_workspace: None,
            root: None,
            workspace: Vec::new(),
            domains: HashMap::new(),
            site_links: HashMap::new(),
            targets: HashMap::new(),
            expose_api_domain: true,
            stop_on_exit: true,
            domain_suffix: default_suffix(),
        }
    }
}

impl LauncherConfig {
    pub fn get_workspace(&self, id: &str) -> Option<&WorkspaceConfig> {
        self.workspaces.iter().find(|ws| ws.id == id)
    }

    pub fn get_workspace_mut(&mut self, id: &str) -> Option<&mut WorkspaceConfig> {
        self.workspaces.iter_mut().find(|ws| ws.id == id)
    }
}

/// 网关（Caddy + 域名解析）的当前可用性，供界面提示与安装入口使用。
#[derive(Clone, Debug, Serialize)]
pub struct GatewayStatus {
    pub caddy_installed: bool,
    pub caddy_running: bool,
    /// Caddy 管理接口是否可用；可用时启动器能热更新路由，不需要管理员。
    pub admin_ready: bool,
    /// `coredns` / `hosts` / 空字符串（未知）。
    pub resolver_mode: String,
    pub domain_suffix: String,
    pub fragment_path: Option<String>,
    /// 已写入动态路由的域名。
    pub routes: Vec<GatewayRoute>,
    /// 尚未解析到 127.0.0.1、需要写 hosts 的域名。
    pub missing_hosts: Vec<String>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct GatewayRoute {
    pub domain: String,
    pub port: u16,
    pub app_id: String,
    pub kind: String,
}
