export type ProcState = "starting" | "running" | "external" | "stopped" | "failed";

export interface FrontendTarget {
  key: string;
  role: string;
  dir: string;
  rel_dir: string;
  title: string;
  system: string;
  port_hint: number;
  domain: string;
  /** 来自应用目录之外的用户端站点（例如 bit-labs-frontend/apps/forum-site）。 */
  external: boolean;
}

/** 应用目录之外发现的可独立运行的前端站点。 */
export interface SiteInfo {
  /** 相对扫描根目录的稳定标识。 */
  id: string;
  name: string;
  title: string;
  dir: string;
  rel_dir: string;
  /** dev server 端口；读不到时为 null，启动后按日志探测。 */
  port: number | null;
  /** 代理或 .env 指向的后端端口。 */
  api_ports: number[];
  /** 实际跟随的应用；null 表示不跟随。 */
  attached_app: string | null;
  /** 关联来自手动配置，而不是按端口自动匹配。 */
  linked_manually: boolean;
}

export interface OwlApp {
  id: string;
  name: string;
  title: string;
  dir: string;
  rel_dir: string;
  has_backend: boolean;
  backend_port: number | null;
  backend_domain: string;
  fronts: FrontendTarget[];
  warnings: string[];
}

export interface ProcStatus {
  key: string;
  workspace_id: string;
  target_key: string;
  app_id: string;
  kind: string;
  label: string;
  state: ProcState;
  state_text: string;
  port: number | null;
  domain: string | null;
  detail: string;
  pid: number | null;
  started_at: number | null;
}

export interface LogLine {
  seq: number;
  stream: string;
  text: string;
}

/** 工作空间卡片里的一行：后端或某个前端。 */
export interface TargetRow {
  /** 全局唯一运行时键：{workspace_id}::{target_key}。 */
  key: string;
  /** 工作区内入口键：{app_id}::backend 或 {app_id}::front::{key}。 */
  targetKey: string;
  role: string;
  domain: string;
  port: number | null;
  state: ProcState | "idle";
  stateText: string;
  detail: string;
  pid: number | null;
}

/** 单个入口的启动覆盖：命令、参数与环境变量；全部为空表示按默认方式启动。 */
export interface TargetOverrides {
  command: string | null;
  args: string[];
  env: Record<string, string>;
}

/** 单个入口当前的启动方式：用于回显「现在怎么启动」和「恢复默认」的目标值。 */
export interface TargetLaunch {
  key: string;
  target_key: string;
  command: string;
  args: string[];
  env: Record<string, string>;
  default_command: string;
  default_args: string[];
  /** 真正会执行的命令行；`ready` 为 false 时这里是找不到命令的原因。 */
  resolved: string;
  ready: boolean;
  custom: boolean;
}

export interface WorkspaceConfig {
  id: string;
  name: string;
  root: string;
  apps: string[];
  domains: Record<string, string>;
  site_links: Record<string, string>;
  targets: Record<string, TargetOverrides>;
}

export interface WorkspaceSnapshot {
  config: LauncherConfig;
  apps: OwlApp[];
  sites: SiteInfo[];
  launches: TargetLaunch[];
}

export interface LauncherConfig {
  workspaces: WorkspaceConfig[];
  active_workspace: string | null;
  expose_api_domain: boolean;
  stop_on_exit: boolean;
  /** 本机调试域名后缀（带前导点），例如 `.bitlabs.test`、`.dev.bit-labs.cn`。 */
  domain_suffix: string;
}

export interface GatewayRoute {
  domain: string;
  port: number;
  app_id: string;
  kind: string;
}

export interface GatewayStatus {
  caddy_installed: boolean;
  caddy_running: boolean;
  admin_ready: boolean;
  resolver_mode: string;
  domain_suffix: string;
  fragment_path: string | null;
  routes: GatewayRoute[];
  missing_hosts: string[];
  message: string | null;
}
