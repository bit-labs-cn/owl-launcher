<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import type { UnlistenFn } from "@tauri-apps/api/event";
import { AppWindow, ArrowDownToLine, Blocks, Boxes, CircleAlert, FolderOpen, Globe2, Layers3, Play, Plus, RefreshCw, Search, Settings2, Square, Trash2, X } from "@lucide/vue";
import { api, onGatewayStatus, onProcLog, onProcStatus, type LogPayload } from "./api";
import { isLiveState } from "./proc-state";
import type { GatewayStatus, LauncherConfig, LogLine, OwlApp, ProcStatus, SiteInfo, TargetLaunch, TargetOverrides, TargetRow } from "./types";
import AppSettings from "./components/AppSettings.vue";
import DiscoveryCard from "./components/DiscoveryCard.vue";
import GatewayPanel from "./components/GatewayPanel.vue";
import LauncherDialog from "./components/LauncherDialog.vue";
import LogDrawer from "./components/LogDrawer.vue";
import WorkspaceCard from "./components/WorkspaceCard.vue";

const config = ref<LauncherConfig>({
  root: null,
  workspace: [],
  domains: {},
  expose_api_domain: true,
  stop_on_exit: true,
  site_links: {},
  domain_suffix: ".bitlabs.test",
  targets: {}
});

const apps = ref<OwlApp[]>([]);
const sites = ref<SiteInfo[]>([]);
const statuses = ref<Record<string, ProcStatus>>({});
const gateway = ref<GatewayStatus | null>(null);
const logs = ref<Record<string, LogLine[]>>({});
const loadedLogs = new Set<string>();
const loadingLogs = new Set<string>();

const search = ref("");
const searchInput = ref<HTMLInputElement | null>(null);
const libraryView = ref<"apps" | "sites">("apps");
const busy = ref(false);
const scanning = ref(false);
const booting = ref(true);
const pendingApps = ref<Record<string, "start" | "stop" | "restart">>({});
const pendingTargets = ref<Record<string, "start" | "stop" | "restart">>({});
/** 每个入口当前的启动方式，用于卡片与设置里回显「现在会执行什么」。 */
const launches = ref<Record<string, TargetLaunch>>({});
const batchAction = ref<"start" | "stop" | null>(null);
const toast = ref<{ text: string; kind: "ok" | "error" } | null>(null);
const unlisteners: UnlistenFn[] = [];
let toastTimer: number | undefined;

const settingsOpen = ref(false);
const settingsFeedback = ref("");
const suffixDraft = ref("");
const editingAppId = ref("");
/** 从某一行齿轮进入设置时，直接展开那一行的启动配置。 */
const editingTargetKey = ref("");
const logVisible = ref(false);
const activeLogKey = ref("");
const drag = ref<{ source: "library" | "workspace"; id: string } | null>(null);
const dropTarget = ref("");
const trashActive = ref(false);

const appsById = computed(() => new Map(apps.value.map(app => [app.id, app])));
const workspaceApps = computed(() =>
  config.value.workspace.map(id => appsById.value.get(id)).filter((app): app is OwlApp => !!app)
);
const availableApps = computed(() => apps.value.filter(app => !config.value.workspace.includes(app.id)));
const discoveryApps = computed(() => {
  const keyword = search.value.trim().toLowerCase();
  if (!keyword) return availableApps.value;
  return availableApps.value.filter(app =>
    [app.title, app.rel_dir, app.name].some(value => value.toLowerCase().includes(keyword))
  );
});
const workspaceRows = computed(() => new Map(workspaceApps.value.map(app => [app.id, rowsOf(app)])));
const allRows = computed(() => [...workspaceRows.value.values()].flat());
const onlineCount = computed(() => allRows.value.filter(row => row.state === "running" || row.state === "external").length);
const startingCount = computed(() => allRows.value.filter(row => row.state === "starting").length);
const canStartAll = computed(() => workspaceApps.value.some(app => !isLive(workspaceRows.value.get(app.id) ?? [])));
const canStopAll = computed(() => Object.values(statuses.value).some(status => isLiveState(status.state)));
const rootName = computed(() => {
  const parts = config.value.root?.split(/[\\/]/).filter(Boolean);
  return parts?.[parts.length - 1] ?? "选择目录";
});
const appEditor = computed(() => appsById.value.get(editingAppId.value));
const editorIndex = computed(() => workspaceApps.value.findIndex(app => app.id === editingAppId.value));
const logTabs = computed(() => workspaceApps.value.flatMap(app => (workspaceRows.value.get(app.id) ?? [])
  .map(row => ({ key: row.key, label: app.title + " · " + row.role }))));
const activeLines = computed(() => logs.value[activeLogKey.value] ?? []);

watch(logTabs, tabs => {
  if (tabs.some(tab => tab.key === activeLogKey.value)) return;
  activeLogKey.value = tabs[0]?.key ?? "";
  if (logVisible.value && activeLogKey.value) void openLogs(activeLogKey.value);
});

function rowsOf(app: OwlApp, useConfiguredDomain = false): TargetRow[] {
  const rows: TargetRow[] = [];
  if (app.has_backend) rows.push(row("后端", app.id + "::backend", app.backend_domain, app.backend_port, useConfiguredDomain));
  for (const front of app.fronts) {
    const port = front.external && front.port_hint > 0 ? front.port_hint : null;
    rows.push(row(front.role, app.id + "::front::" + front.key, front.domain, port, useConfiguredDomain));
  }
  return rows;
}

function row(role: string, key: string, domain: string, port: number | null, useConfiguredDomain: boolean): TargetRow {
  const status = statuses.value[key];
  const active = status && isLiveState(status.state);
  return {
    key,
    role,
    domain: active && !useConfiguredDomain ? status.domain ?? domain : domain,
    port: active ? status.port ?? port : port,
    state: status?.state ?? "idle",
    stateText: status?.state_text ?? "未启动",
    detail: status?.detail ?? "",
    pid: status?.pid ?? null
  };
}

function isLive(rows: TargetRow[]) {
  return rows.some(item => isLiveState(item.state));
}

function reason(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

function notify(text: string, kind: "ok" | "error" = "ok") {
  toast.value = { text, kind };
  window.clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => { toast.value = null; }, kind === "error" ? 8000 : 3600);
}

async function loadStatuses() {
  const list = await api.getStatuses();
  statuses.value = Object.fromEntries(list.map(status => [status.key, status]));
}

/** 启动方式与扫描结果、配置一起刷新：命令被覆盖或重新扫描后，回显都要跟着变。 */
async function loadLaunches() {
  const list = await api.targetLaunches();
  launches.value = Object.fromEntries(list.map(item => [item.key, item]));
}

async function scan(root: string | null) {
  scanning.value = true;
  try {
    apps.value = await api.scanApps(root);
    const [nextConfig, nextSites] = await Promise.all([api.getConfig(), api.sites(), loadStatuses(), loadLaunches()]);
    config.value = nextConfig;
    sites.value = nextSites;
  } finally {
    scanning.value = false;
  }
}

async function runBusy(action: () => Promise<void>) {
  if (busy.value) return;
  busy.value = true;
  try {
    await action();
  } finally {
    busy.value = false;
  }
}

async function rescan(pickDirectory = false) {
  try {
    await runBusy(async () => {
      const root = pickDirectory ? await api.pickDirectory() : config.value.root;
      if (pickDirectory && !root) return;
      await scan(root);
      notify("已发现 " + apps.value.length + " 个应用");
    });
  } catch (error) {
    notify(reason(error), "error");
  }
}

async function persist(next: LauncherConfig) {
  await runBusy(async () => {
    apps.value = await api.saveConfig(next);
    config.value = next;
  });
}

async function addToWorkspace(id: string, before?: string) {
  if (config.value.workspace.includes(id) || !appsById.value.has(id)) return;
  const workspace = [...config.value.workspace];
  const index = before ? workspace.indexOf(before) : -1;
  workspace.splice(index < 0 ? workspace.length : index, 0, id);
  try {
    await persist({ ...config.value, workspace });
    notify("已加入 " + (appsById.value.get(id)?.title ?? "工作空间"));
  } catch (error) {
    notify(reason(error), "error");
  }
}

async function removeFromWorkspace() {
  const id = editingAppId.value;
  await persist({ ...config.value, workspace: config.value.workspace.filter(item => item !== id) });
  editingAppId.value = "";
  notify("已移出工作空间");
}

async function moveBefore(id: string, before?: string) {
  if (id === before || !config.value.workspace.includes(id)) return;
  const workspace = config.value.workspace.filter(item => item !== id);
  const index = before ? workspace.indexOf(before) : -1;
  workspace.splice(index < 0 ? workspace.length : index, 0, id);
  await persist({ ...config.value, workspace });
}

async function moveFromSettings(offset: number) {
  const target = editorIndex.value + offset;
  if (target < 0 || target >= workspaceApps.value.length) return;
  const next = workspaceApps.value[target + (offset > 0 ? 1 : 0)];
  await moveBefore(editingAppId.value, next?.id);
}

async function controlApp(id: string, action: "start" | "stop" | "restart") {
  if (pendingApps.value[id] || batchAction.value || hasPendingTarget(id)) return;
  pendingApps.value[id] = action;
  try {
    await (action === "start" ? api.startApp(id) : action === "stop" ? api.stopApp(id) : api.restartApp(id));
  } catch (error) {
    notify(reason(error), "error");
  } finally {
    delete pendingApps.value[id];
  }
}

function hasPendingTarget(appId: string) {
  return Object.keys(pendingTargets.value).some(key => key.startsWith(appId + "::"));
}

async function controlTarget(appId: string, key: string, action: "start" | "stop" | "restart") {
  if (busy.value || batchAction.value || pendingTargets.value[key] || pendingApps.value[appId]) return;

  pendingTargets.value[key] = action;
  try {
    await (action === "start" ? api.startTarget(key) : action === "stop" ? api.stopTarget(key) : api.restartTarget(key));
  } catch (error) {
    notify(reason(error), "error");
  } finally {
    delete pendingTargets.value[key];
  }
}

async function controlWorkspace(action: "start" | "stop") {
  if (batchAction.value || Object.keys(pendingApps.value).length || Object.keys(pendingTargets.value).length) return;
  batchAction.value = action;
  try {
    if (action === "start") {
      await api.startWorkspace();
      notify("已发出启动指令");
    } else {
      await api.stopAll();
      notify("已发出停止指令");
    }
  } catch (error) {
    notify(reason(error), "error");
  } finally {
    batchAction.value = null;
  }
}

async function openDomain(domain: string) {
  try {
    await api.openUrl("http://" + domain);
  } catch (error) {
    notify(reason(error), "error");
  }
}

const autoLink = "__auto__";

async function changeSiteLink(site: SiteInfo, event: Event) {
  const select = event.target as HTMLSelectElement;
  try {
    await runBusy(async () => {
      apps.value = await api.setSiteLink(site.id, select.value === autoLink ? null : select.value);
      [config.value, sites.value] = await Promise.all([api.getConfig(), api.sites()]);
    });
  } catch (error) {
    select.value = site.linked_manually ? site.attached_app ?? "" : autoLink;
    notify(reason(error), "error");
  }
}

async function saveDomain(key: string, value: string) {
  await runBusy(async () => {
    apps.value = await api.setDomain(key, value);
    config.value = await api.getConfig();
    await refreshGatewayAfterSave();
  });
}

async function savePort(id: string, port: number) {
  await runBusy(async () => {
    apps.value = await api.setBackendPort(id, port);
    sites.value = await api.sites();
  });
}

/** 保存单个入口的启动配置；三个字段都留空时后端会删掉这条覆盖，回到默认启动方式。 */
async function saveOverrides(key: string, value: TargetOverrides) {
  config.value = await api.setTargetOverrides(key, value);
  await loadLaunches();
}

/** 从卡片某一行直接打开它的启动配置，不用再去找应用设置的入口。 */
function configureTarget(appId: string, key: string) {
  editingTargetKey.value = key;
  editingAppId.value = appId;
}

/** 应用级设置入口：不聚焦任何一行，展开状态由用户自己点。 */
function openAppSettings(appId: string) {
  editingTargetKey.value = "";
  editingAppId.value = appId;
}

async function refreshGatewayAfterSave() {
  try {
    gateway.value = await api.syncGateway();
  } catch (error) {
    throw new Error("配置已保存，网关同步失败。" + reason(error));
  }
}

function openSettings() {
  suffixDraft.value = config.value.domain_suffix;
  settingsFeedback.value = "";
  settingsOpen.value = true;
}

async function updatePreference(key: "expose_api_domain" | "stop_on_exit", event: Event) {
  const input = event.target as HTMLInputElement;
  try {
    await persist({ ...config.value, [key]: input.checked });
    settingsFeedback.value = "";
  } catch (error) {
    input.checked = config.value[key];
    settingsFeedback.value = reason(error);
  }
}

async function applySuffix() {
  try {
    await runBusy(async () => {
      try {
        await api.setDomainSuffix(suffixDraft.value.trim());
      } finally {
        [config.value, apps.value, gateway.value, sites.value] = await Promise.all([api.getConfig(), api.apps(), api.gatewayStatus(), api.sites()]);
        suffixDraft.value = config.value.domain_suffix;
      }
    });
    settingsFeedback.value = "";
  } catch (error) {
    settingsFeedback.value = reason(error);
  }
}

async function openLogs(key: string) {
  activeLogKey.value = key;
  logVisible.value = true;
  if (loadedLogs.has(key) || loadingLogs.has(key)) return;
  loadingLogs.add(key);
  try {
    const history = await api.getLogs(key);
    const merged = new Map(history.map(line => [line.seq, line]));
    for (const line of logs.value[key] ?? []) merged.set(line.seq, line);
    logs.value[key] = [...merged.values()].sort((a, b) => a.seq - b.seq).slice(-2000);
    loadedLogs.add(key);
  } catch (error) {
    notify(reason(error), "error");
  } finally {
    loadingLogs.delete(key);
  }
}

function toggleLogs() {
  if (logVisible.value) {
    logVisible.value = false;
  } else if (activeLogKey.value || logTabs.value.length) {
    void openLogs(activeLogKey.value || logTabs.value[0].key);
  } else {
    logVisible.value = true;
  }
}

async function clearLogs(key: string) {
  if (!key || loadingLogs.has(key)) return;
  const buffer = logs.value[key] ?? [];
  const last = buffer[buffer.length - 1]?.seq ?? 0;
  loadingLogs.add(key);
  try {
    await api.clearLogs(key);
    logs.value[key] = (logs.value[key] ?? []).filter(line => line.seq > last);
    loadedLogs.add(key);
  } catch (error) {
    notify(reason(error), "error");
  } finally {
    loadingLogs.delete(key);
  }
}

function appendLog({ key, line }: LogPayload) {
  logs.value[key] ??= [];
  const buffer = logs.value[key];
  buffer.push(line);
  if (buffer.length > 2000) buffer.splice(0, buffer.length - 2000);
}

async function gatewayAction(action: "refresh" | "sync" | "install" | "apply" | "hosts") {
  try {
    await runBusy(async () => {
      if (action === "hosts") {
        try {
          notify(await api.authorizeGatewayHosts());
        } finally {
          gateway.value = await api.gatewayStatus();
        }
      } else if (action === "install" || action === "apply") {
        const message = await (action === "install" ? api.installGateway() : api.applyGateway());
        gateway.value = await (action === "apply" ? api.syncGateway() : api.gatewayStatus());
        notify(message);
      } else {
        gateway.value = await (action === "sync" ? api.syncGateway() : api.gatewayStatus());
        if (action === "sync") {
          const message = gateway.value.message;
          notify(message ?? "网关已同步", message ? "error" : "ok");
        }
      }
    });
  } catch (error) {
    notify(reason(error), "error");
  }
}

function startDrag(event: DragEvent, source: "library" | "workspace", id: string) {
  if (busy.value || !event.dataTransfer) return;
  drag.value = { source, id };
  event.dataTransfer.setData("application/x-owl-launcher", id);
  event.dataTransfer.effectAllowed = "move";
}

function resetDrag() {
  drag.value = null;
  dropTarget.value = "";
  trashActive.value = false;
}

function onDragOver(event: DragEvent, before = "") {
  if (!drag.value || busy.value) return;
  event.preventDefault();
  dropTarget.value = before;
  if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
}

async function onWorkspaceDrop(event: DragEvent, before?: string) {
  if (!drag.value) return;
  event.preventDefault();
  const { source, id } = drag.value;
  resetDrag();
  if (busy.value) return;
  try {
    if (source === "library") await addToWorkspace(id, before);
    else await moveBefore(id, before);
  } catch (error) {
    notify(reason(error), "error");
  }
}

async function onTrashDrop(event: DragEvent) {
  const id = drag.value?.source === "workspace" ? drag.value.id : null;
  resetDrag();
  if (!id || busy.value) return;
  event.preventDefault();
  try {
    await persist({ ...config.value, workspace: config.value.workspace.filter(item => item !== id) });
    notify("已移出工作空间");
  } catch (error) {
    notify(reason(error), "error");
  }
}

function onShortcut(event: KeyboardEvent) {
  if (event.defaultPrevented || event.isComposing || settingsOpen.value || editingAppId.value) return;
  if (!(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey) return;
  if (event.key.toLowerCase() === "k") {
    event.preventDefault();
    libraryView.value = "apps";
    void nextTick(() => searchInput.value?.focus());
  }
  if (event.key.toLowerCase() === "j") {
    event.preventDefault();
    toggleLogs();
  }
}

onMounted(async () => {
  window.addEventListener("keydown", onShortcut);
  try {
    unlisteners.push(await onProcStatus(status => { statuses.value[status.key] = status; }));
    unlisteners.push(await onProcLog(appendLog));
    unlisteners.push(await onGatewayStatus(status => { gateway.value = status; }));
    config.value = await api.getConfig();
    if (config.value.root) await scan(config.value.root);
    gateway.value = await api.gatewayStatus();
  } catch (error) {
    notify(reason(error), "error");
  } finally {
    booting.value = false;
  }
});

onUnmounted(() => {
  for (const off of unlisteners) off();
  window.removeEventListener("keydown", onShortcut);
  window.clearTimeout(toastTimer);
});
</script>

<template>
  <div class="app" @dragend="resetDrag">
    <header class="topbar">
      <div class="brand">
        <span class="brand__mark"><Layers3 :size="22" :stroke-width="1.8" /></span>
        <div><strong>owl launcher</strong><span>本地开发控制台</span></div>
      </div>

      <div class="root-control">
        <button class="root-button" :disabled="booting || busy" :title="config.root ?? '选择工作区目录'" aria-label="选择工作区目录" @click="rescan(true)">
          <FolderOpen :size="17" />
          <span class="root-button__name truncate">{{ rootName }}</span>
          <span v-if="config.root" class="root-button__path mono truncate">{{ config.root }}</span>
        </button>
        <button class="btn btn--icon scan-button" :disabled="booting || busy" title="重新扫描工作区" aria-label="重新扫描工作区" @click="rescan()">
          <RefreshCw :size="16" :class="{ 'is-spinning': scanning }" />
        </button>
      </div>

      <button class="btn topbar__settings" :disabled="booting" @click="openSettings"><Settings2 :size="16" />设置</button>
    </header>

    <main class="pane">
      <aside class="library" aria-labelledby="library-title">
        <header class="library__head">
          <div class="section-mark"><Blocks :size="17" /></div>
          <h2 id="library-title">资源发现</h2>
          <button class="btn btn--icon btn--ghost" :disabled="booting || busy" aria-label="刷新项目" title="刷新项目" @click="rescan()">
            <RefreshCw :size="15" :class="{ 'is-spinning': scanning }" />
          </button>
        </header>

        <div class="library__controls">
          <div class="library__switch" aria-label="资源类型">
            <button :class="{ 'is-active': libraryView === 'apps' }" :aria-pressed="libraryView === 'apps'" @click="libraryView = 'apps'">
              应用 <span>{{ availableApps.length }}</span>
            </button>
            <button :class="{ 'is-active': libraryView === 'sites' }" :aria-pressed="libraryView === 'sites'" @click="libraryView = 'sites'">
              独立站点 <span>{{ sites.length }}</span>
            </button>
          </div>
          <div v-show="libraryView === 'apps'" class="search-field">
            <Search :size="16" aria-hidden="true" />
            <input ref="searchInput" v-model="search" placeholder="搜索应用…" aria-label="搜索应用" spellcheck="false" />
            <button v-if="search" class="search-clear" aria-label="清空搜索" @click="search = ''; searchInput?.focus()"><X :size="14" /></button>
            <kbd v-else>Ctrl K</kbd>
          </div>
        </div>

        <div class="library__scroll">
          <div v-if="libraryView === 'apps'" class="discovery-list">
            <DiscoveryCard v-for="app in discoveryApps" :key="app.id" :app="app" :disabled="busy" @add="addToWorkspace(app.id)" @configure="openAppSettings(app.id)" @dragstart="startDrag($event, 'library', app.id)" />
            <p v-if="!discoveryApps.length" class="library__empty meta">
              {{ scanning || booting ? '正在扫描工作区…' : search.trim() ? '没有匹配的应用。' : '没有可加入的应用。' }}
            </p>
          </div>

          <div v-else class="sites">
            <p class="meta sites__hint">选择独立前端要跟随启动的应用。</p>
            <article v-for="site in sites" :key="site.id" class="site">
              <div class="site__head">
                <span class="section-mark"><Globe2 :size="15" /></span>
                <div class="site__title">
                  <h3>{{ site.title }}</h3>
                  <p class="meta mono truncate" :title="site.rel_dir">{{ site.rel_dir }}</p>
                  <p class="meta">端口 {{ site.port ?? "待探测" }} · API {{ site.api_ports.join(" / ") || "未声明" }}</p>
                </div>
              </div>
              <select class="input" :aria-label="site.title + '跟随应用'" :disabled="busy" :value="site.linked_manually ? site.attached_app ?? '' : autoLink" @change="changeSiteLink(site, $event)">
                <option :value="autoLink">自动关联{{ site.attached_app && !site.linked_manually ? ' · ' + (appsById.get(site.attached_app)?.title ?? site.attached_app) : '' }}</option>
                <option value="">不跟随</option>
                <option v-if="site.linked_manually && site.attached_app && !appsById.has(site.attached_app)" :value="site.attached_app">已关联的应用不在当前目录</option>
                <option v-for="app in apps" :key="app.id" :value="app.id">{{ app.title }}</option>
              </select>
            </article>
            <p v-if="!sites.length" class="library__empty meta">没有发现独立前端站点。</p>
          </div>
        </div>
        <div class="library__foot"><Plus :size="15" /><span>点击加号或拖拽应用加入</span></div>
      </aside>

      <section class="workspace" aria-labelledby="workspace-title" @dragover="onDragOver($event)" @drop="onWorkspaceDrop($event)">
        <header class="workspace-hero">
          <div class="workspace-hero__content">
            <h1 id="workspace-title">工作空间</h1>
            <div class="workspace-hero__metrics">
              <span><AppWindow :size="16" /> <strong>{{ workspaceApps.length }}</strong> 个应用</span>
              <span><span class="status-dot" :class="{ 'status-dot--on': onlineCount }"></span> <strong>{{ onlineCount }}</strong> / {{ allRows.length }} 个服务在线</span>
              <span v-if="startingCount"><span class="status-dot status-dot--pending"></span>{{ startingCount }} 个启动中</span>
            </div>
          </div>
          <div class="hero-art" aria-hidden="true">
            <div class="hero-art__orbit hero-art__orbit--outer"><i></i><i></i></div>
            <div class="hero-art__orbit hero-art__orbit--inner"><i></i></div>
            <span class="hero-art__tile"><Layers3 :size="50" :stroke-width="1.25" /></span>
          </div>
        </header>

        <header class="workspace__bar">
          <h2>工作空间应用</h2>
          <div class="workspace__actions">
            <button class="btn btn--stop" :disabled="!canStopAll || !!batchAction || !!Object.keys(pendingApps).length || !!Object.keys(pendingTargets).length" @click="controlWorkspace('stop')">
              <span v-if="batchAction === 'stop'" class="spinner"></span><Square v-else :size="14" />
              {{ batchAction === 'stop' ? '正在停止' : '停止全部' }}
            </button>
            <button class="btn btn--primary" :disabled="!canStartAll || !!batchAction || !!Object.keys(pendingApps).length || !!Object.keys(pendingTargets).length" @click="controlWorkspace('start')">
              <span v-if="batchAction === 'start'" class="spinner"></span><Play v-else :size="16" />
              {{ batchAction === 'start' ? '正在启动' : '启动全部' }}
            </button>
          </div>
        </header>

        <div v-if="workspaceApps.length" class="workspace__grid">
          <div
            v-for="app in workspaceApps"
            :key="app.id"
            class="drop-slot"
            :class="{ 'drop-slot--active': !!drag && dropTarget === app.id && drag.id !== app.id }"
            @dragover.stop="onDragOver($event, app.id)"
            @drop.stop="onWorkspaceDrop($event, app.id)"
          >
            <WorkspaceCard
              :app="app"
              :rows="workspaceRows.get(app.id) ?? []"
              :live="isLive(workspaceRows.get(app.id) ?? [])"
              :pending="pendingApps[app.id]"
              :pending-targets="pendingTargets"
              :launches="launches"
              :disabled="busy || !!batchAction"
              :active-log-key="logVisible ? activeLogKey : ''"
              @start="controlApp(app.id, 'start')"
              @stop="controlApp(app.id, 'stop')"
              @restart="controlApp(app.id, 'restart')"
              @target-start="controlTarget(app.id, $event, 'start')"
              @target-stop="controlTarget(app.id, $event, 'stop')"
              @target-restart="controlTarget(app.id, $event, 'restart')"
              @target-configure="configureTarget(app.id, $event)"
              @configure="openAppSettings(app.id)"
              @open="openDomain"
              @logs="openLogs"
              @dragstart="startDrag($event, 'workspace', app.id)"
            />
          </div>
        </div>

        <div v-else class="workspace-empty" :class="{ 'workspace-empty--drop': !!drag }">
          <span class="workspace-empty__icon"><Boxes :size="26" :stroke-width="1.6" /></span>
          <h3>{{ booting ? '正在加载工作空间' : '工作空间还没有应用' }}</h3>
          <p v-if="!booting">{{ config.root ? '从左栏添加应用，或将应用拖到这里。' : '选择项目目录后，启动器会扫描可用的 owl 应用。' }}</p>
          <button v-if="!booting && !config.root" class="btn btn--soft" :disabled="busy" @click="rescan(true)"><FolderOpen :size="16" />选择目录</button>
        </div>

        <div v-if="drag" class="drop-actions">
          <div v-if="drag.source === 'workspace'" class="trash" :class="{ 'trash--active': trashActive }" @dragover.prevent.stop="trashActive = true; dropTarget = ''" @dragleave="trashActive = false" @drop.stop="onTrashDrop">
            <Trash2 :size="16" />拖到这里移出
          </div>
          <div class="trash drop-append" @dragover.stop="onDragOver($event)" @drop.stop="onWorkspaceDrop($event)"><ArrowDownToLine :size="16" />放到末尾</div>
        </div>
      </section>

      <aside class="inspector">
        <GatewayPanel :gateway="gateway" :busy="busy || booting" :loading="booting" @refresh="gatewayAction('refresh')" @sync="gatewayAction('sync')" @install="gatewayAction('install')" @apply="gatewayAction('apply')" @hosts="gatewayAction('hosts')" @open="openDomain" />
      </aside>
    </main>

    <LogDrawer :tabs="logTabs" :active-key="activeLogKey" :lines="activeLines" :visible="logVisible" @select="openLogs" @clear="clearLogs" @toggle="toggleLogs" />

    <LauncherDialog v-if="settingsOpen" title="启动器设置" @close="settingsOpen = false">
      <label class="setting-toggle">
        <span><strong>后端 API 域名</strong><small>为后端额外分配带 -api 的本地域名。</small></span>
        <input class="switch" type="checkbox" :checked="config.expose_api_domain" :disabled="busy" @change="updatePreference('expose_api_domain', $event)" />
      </label>
      <label class="setting-toggle">
        <span><strong>退出时停止进程</strong><small>关闭启动器时停止进程并清空本机路由。</small></span>
        <input class="switch" type="checkbox" :checked="config.stop_on_exit" :disabled="busy" @change="updatePreference('stop_on_exit', $event)" />
      </label>

      <form class="setting-group" @submit.prevent="applySuffix">
        <label for="settings-suffix">域名后缀</label>
        <div class="input-action">
          <input id="settings-suffix" v-model="suffixDraft" class="input mono" placeholder=".bitlabs.test" spellcheck="false" :disabled="busy" />
          <button class="btn btn--soft" :disabled="busy || !suffixDraft.trim() || suffixDraft.trim() === config.domain_suffix">应用后缀</button>
        </div>
        <p class="meta">修改后缀会更新 dev/ 下的 Caddyfile、Corefile 与 hosts。使用 CoreDNS 时，需以管理员身份重新运行 <code>dev.cmd install</code>。</p>
      </form>
      <p v-if="settingsFeedback" class="form-feedback form-feedback--error" role="alert">{{ settingsFeedback }}</p>

      <template #footer="{ close }"><button class="btn" @click="close">完成</button></template>
    </LauncherDialog>

    <AppSettings
      v-if="appEditor"
      :key="appEditor.id"
      :app="appEditor"
      :rows="editorIndex >= 0 ? rowsOf(appEditor, true) : []"
      :live="isLive(rowsOf(appEditor)) || !!pendingApps[appEditor.id]"
      :in-workspace="editorIndex >= 0"
      :can-move-up="editorIndex > 0"
      :can-move-down="editorIndex >= 0 && editorIndex < workspaceApps.length - 1"
      :suffix="config.domain_suffix"
      :save-domain="saveDomain"
      :save-port="savePort"
      :overrides="config.targets"
      :launches="launches"
      :focus-key="editingTargetKey"
      :save-overrides="saveOverrides"
      :move="moveFromSettings"
      :remove="removeFromWorkspace"
      @close="editingAppId = ''; editingTargetKey = ''"
    />

    <Transition name="toast">
      <div v-if="toast" class="toast" :class="{ 'toast--error': toast.kind === 'error' }" :role="toast.kind === 'error' ? 'alert' : 'status'">
        <CircleAlert v-if="toast.kind === 'error'" :size="17" /><span v-else class="status-dot"></span>
        <span>{{ toast.text }}</span>
        <button class="btn btn--icon btn--ghost" aria-label="关闭提示" @click="toast = null"><X :size="14" /></button>
      </div>
    </Transition>
  </div>
</template>
