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
  TargetOverrides
} from "./types";

export const api = {
  scanApps: (root?: string | null) =>
    invoke<OwlApp[]>("scan_apps", { root: root ?? null }),
  getConfig: () => invoke<LauncherConfig>("get_config"),
  saveConfig: (config: LauncherConfig) =>
    invoke<OwlApp[]>("save_config", { config }),
  apps: () => invoke<OwlApp[]>("apps"),
  sites: () => invoke<SiteInfo[]>("sites"),
  setSiteLink: (siteId: string, appId: string | null) =>
    invoke<OwlApp[]>("set_site_link", { siteId, appId }),
  setBackendPort: (appId: string, port: number) =>
    invoke<OwlApp[]>("set_backend_port", { appId, port }),
  setDomainSuffix: (suffix: string) =>
    invoke<OwlApp[]>("set_domain_suffix", { suffix }),
  setDomain: (key: string, domain: string) =>
    invoke<OwlApp[]>("set_domain", { key, domain }),
  /** 保存单个入口的命令、启动参数与环境变量，下次启动生效。 */
  setTargetOverrides: (key: string, overrides: TargetOverrides) =>
    invoke<LauncherConfig>("set_target_overrides", { key, overrides }),
  /** 所有入口当前的启动方式与扫描默认值，用于回显和「恢复默认」。 */
  targetLaunches: () => invoke<TargetLaunch[]>("target_launches"),
  startApp: (appId: string) => invoke<void>("start_app", { appId }),
  startWorkspace: () => invoke<number>("start_workspace"),
  stopApp: (appId: string) => invoke<void>("stop_app", { appId }),
  restartApp: (appId: string) => invoke<void>("restart_app", { appId }),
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
