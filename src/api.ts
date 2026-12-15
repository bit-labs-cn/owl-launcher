import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  GatewayStatus,
  LauncherConfig,
  LogLine,
  OwlApp,
  ProcStatus,
  SiteInfo,
  TargetLaunch,
  TargetOverrides,
  WorkspaceSnapshot
} from "./types";

export const api = {
  scanApps: (root?: string | null, workspaceId?: string | null) =>
    invoke<OwlApp[]>("scan_apps", { workspaceId: workspaceId ?? null, root: root ?? null }),
  openWorkspace: (root: string) =>
    invoke<WorkspaceSnapshot>("open_workspace", { root }),
  switchWorkspace: (workspaceId: string) =>
    invoke<WorkspaceSnapshot>("switch_workspace", { workspaceId }),
  closeWorkspace: (workspaceId: string, stopRunning = true) =>
    invoke<WorkspaceSnapshot>("close_workspace", { workspaceId, stopRunning }),
  getConfig: () => invoke<LauncherConfig>("get_config"),
  saveConfig: (config: LauncherConfig) =>
    invoke<OwlApp[]>("save_config", { config }),
  apps: (workspaceId?: string | null) =>
    invoke<OwlApp[]>("apps", { workspaceId: workspaceId ?? null }),
  sites: (workspaceId?: string | null) =>
    invoke<SiteInfo[]>("sites", { workspaceId: workspaceId ?? null }),
  setSiteLink: (siteId: string, appId: string | null, workspaceId?: string | null) =>
    invoke<OwlApp[]>("set_site_link", { workspaceId: workspaceId ?? null, siteId, appId }),
  setBackendPort: (appId: string, port: number, workspaceId?: string | null) =>
    invoke<OwlApp[]>("set_backend_port", { workspaceId: workspaceId ?? null, appId, port }),
  setDomainSuffix: (suffix: string) =>
    invoke<OwlApp[]>("set_domain_suffix", { suffix }),
  setDomain: (key: string, domain: string, workspaceId?: string | null) =>
    invoke<OwlApp[]>("set_domain", { workspaceId: workspaceId ?? null, key, domain }),
  /** 保存单个入口的命令、启动参数与环境变量，下次启动生效。 */
  setTargetOverrides: (key: string, overrides: TargetOverrides, workspaceId?: string | null) =>
    invoke<LauncherConfig>("set_target_overrides", { workspaceId: workspaceId ?? null, key, overrides }),
  /** 所有入口当前的启动方式与扫描默认值，用于回显和「恢复默认」。 */
  targetLaunches: (workspaceId?: string | null) =>
    invoke<TargetLaunch[]>("target_launches", { workspaceId: workspaceId ?? null }),
  startApp: (appId: string, workspaceId?: string | null) =>
    invoke<void>("start_app", { workspaceId: workspaceId ?? null, appId }),
  startWorkspace: (workspaceId?: string | null) =>
    invoke<number>("start_workspace", { workspaceId: workspaceId ?? null }),
  stopWorkspace: (workspaceId?: string | null) =>
    invoke<void>("stop_workspace", { workspaceId: workspaceId ?? null }),
  stopApp: (appId: string, workspaceId?: string | null) =>
    invoke<void>("stop_app", { workspaceId: workspaceId ?? null, appId }),
  restartApp: (appId: string, workspaceId?: string | null) =>
    invoke<void>("restart_app", { workspaceId: workspaceId ?? null, appId }),
  /** 单入口（后端或某一个前端）控制，key 来自扫描结果，例如 `owl-portal::backend`。 */
  startTarget: (key: string) => invoke<void>("start_target", { key }),
  stopTarget: (key: string) => invoke<void>("stop_target", { key }),
  restartTarget: (key: string) => invoke<void>("restart_target", { key }),
  stopAll: () => invoke<void>("stop_all"),
  getStatuses: () => invoke<ProcStatus[]>("get_statuses"),
  getLogs: (key: string) => invoke<LogLine[]>("get_logs", { key }),
  clearLogs: (key: string) => invoke<void>("clear_logs", { key }),
  openUrl: (url: string) => invoke<void>("open_url", { url }),
  pickDirectory: () => invoke<string | null>("pick_directory"),
  gatewayStatus: () => invoke<GatewayStatus>("gateway_status"),
  syncGateway: () => invoke<GatewayStatus>("sync_gateway"),
  authorizeGatewayHosts: () => invoke<string>("authorize_gateway_hosts"),
  installGateway: () => invoke<string>("install_gateway"),
  applyGateway: () => invoke<string>("apply_gateway")
};

export interface LogPayload {
  key: string;
  line: LogLine;
}

export function onProcStatus(handler: (status: ProcStatus) => void): Promise<UnlistenFn> {
  return listen<ProcStatus>("proc-status", event => handler(event.payload));
}

export function onProcLog(handler: (payload: LogPayload) => void): Promise<UnlistenFn> {
  return listen<LogPayload>("proc-log", event => handler(event.payload));
}

export function onGatewayStatus(
  handler: (status: GatewayStatus) => void
): Promise<UnlistenFn> {
  return listen<GatewayStatus>("gateway-status", event => handler(event.payload));
}
