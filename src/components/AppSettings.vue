<script setup lang="ts">
import { reactive, ref, watch } from "vue";
import { ArrowDown, ArrowUp, ChevronRight, RotateCcw, Trash2 } from "@lucide/vue";
import type { OwlApp, TargetLaunch, TargetOverrides, TargetRow } from "../types";
import LauncherDialog from "./LauncherDialog.vue";

const props = defineProps<{
  app: OwlApp;
  rows: TargetRow[];
  live: boolean;
  inWorkspace: boolean;
  canMoveUp: boolean;
  canMoveDown: boolean;
  suffix: string;
  saveDomain: (key: string, value: string) => Promise<void>;
  savePort: (appId: string, port: number) => Promise<void>;
  overrides: Record<string, TargetOverrides>;
  /** 每个入口当前会执行的命令与实际解析结果。 */
  launches: Record<string, TargetLaunch>;
  /** 从卡片某一行进来时，默认展开这一行。 */
  focusKey?: string;
  saveOverrides: (key: string, value: TargetOverrides) => Promise<void>;
  move: (offset: number) => Promise<void>;
  remove: () => Promise<void>;
}>();

const emit = defineEmits<{ close: [] }>();

interface Draft {
  open: boolean;
  command: string;
  args: string;
  env: string;
  /** 用户改过但还没保存，配置刷新时不要覆盖他正在编辑的内容。 */
  dirty: boolean;
}

const port = ref(props.app.backend_port?.toString() ?? "");
const domains = reactive(Object.fromEntries(props.rows.map(row => [row.targetKey, row.domain])));
const drafts = reactive<Record<string, Draft>>({});
const saving = ref("");
const feedback = ref<{ key: string; text: string; error: boolean } | null>(null);

function launchOf(key: string) {
  return props.launches[key];
}

/**
 * 表单初始值就是当前会执行的命令：没自定义时填的是扫描出来的默认值，
 * 用户想改就直接改，不改就是默认。
 */
function draftOf(row: TargetRow): Draft {
  const saved = props.overrides[row.targetKey];
  const launch = launchOf(row.key);
  return {
    open: false,
    command: saved?.command ?? launch?.command ?? "",
    args: formatArgs(saved ? saved.args : launch?.args ?? []),
    env: formatEnv(saved?.env ?? {}),
    dirty: false
  };
}

function refreshDrafts() {
  for (const row of props.rows) {
    const current = drafts[row.key];
    if (current?.dirty) continue;
    drafts[row.key] = { ...draftOf(row), open: current?.open ?? false };
  }
}

watch(() => props.launches, refreshDrafts, { immediate: true, deep: true });
// 重新扫描可能给应用带来新的前端入口，表单草稿要跟着补齐，避免模板取到空草稿。
watch(() => props.rows, refreshDrafts, { deep: false });

watch(() => props.focusKey, key => {
  if (!key) return;
  const draft = drafts[key];
  if (draft) draft.open = true;
}, { immediate: true });

function custom(key: string) {
  return !!launchOf(key)?.custom;
}

/** 折叠状态下的摘要：直接显示现在会执行的命令与参数，是否自定义由右侧标记体现。 */
function summary(key: string) {
  const launch = launchOf(key);
  if (!launch) return "读取启动方式…";

  const resolved = launch.command + (launch.args.length ? " " + formatArgs(launch.args) : "");
  const env = Object.keys(launch.env).length;
  return resolved + (env ? ` · ${env} 个环境变量` : "");
}

/** 有引号时命令或参数里可能出现空格，这里原样展示会误导，改用实际解析结果。 */
function effective(key: string) {
  return launchOf(key)?.resolved ?? "";
}

/** 与 Rust 侧 parse 保持一致：空白分隔，支持单双引号包住带空格的参数。 */
function parseArgs(text: string) {
  const result: string[] = [];
  let current = "";
  let quote = "";

  for (const ch of text) {
    if (quote) {
      if (ch === quote) quote = "";
      else current += ch;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      continue;
    }
    if (/\s/.test(ch)) {
      if (current) result.push(current);
      current = "";
      continue;
    }
    current += ch;
  }
  if (current) result.push(current);

  return result;
}

function formatArgs(args: string[]) {
  return args
    .map(arg => (arg && /\s/.test(arg) ? '"' + arg + '"' : arg))
    .join(" ");
}

function parseEnv(text: string) {
  const env: Record<string, string> = {};

  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line || line.startsWith("#")) continue;

    const index = line.indexOf("=");
    if (index <= 0) throw new Error("环境变量要写成 KEY=VALUE，每行一条：" + line);
    env[line.slice(0, index).trim()] = line.slice(index + 1).trim();
  }

  return env;
}

function formatEnv(env: Record<string, string>) {
  return Object.entries(env)
    .map(([name, value]) => name + "=" + value)
    .join("\n");
}

function toggle(key: string) {
  drafts[key].open = !drafts[key].open;
}

async function run(key: string, action: () => Promise<void>, success: string) {
  if (saving.value) return;
  saving.value = key;
  feedback.value = null;
  try {
    await action();
    feedback.value = { key, text: success, error: false };
  } catch (error) {
    feedback.value = { key, text: error instanceof Error ? error.message : String(error), error: true };
  } finally {
    saving.value = "";
  }
}

function updateDomain(row: TargetRow) {
  const value = (domains[row.targetKey] ?? "").trim().toLowerCase();
  void run(row.targetKey, async () => {
    await props.saveDomain(row.targetKey, value);
    domains[row.targetKey] = props.rows.find(item => item.targetKey === row.targetKey)?.domain ?? value;
  }, "已保存域名");
}

function updatePort() {
  const value = Number(port.value.trim());
  if (!/^\d+$/.test(port.value.trim()) || !Number.isInteger(value) || value < 1024 || value > 65535) {
    feedback.value = { key: "port", text: "请输入 1024 至 65535 之间的整数。", error: true };
    return;
  }
  void run("port", async () => {
    await props.savePort(props.app.id, value);
    port.value = String(value);
  }, "已保存端口，下次启动时生效");
}

function updateOverrides(row: TargetRow) {
  const draft = drafts[row.key];
  let env: Record<string, string>;
  try {
    env = parseEnv(draft.env);
  } catch (error) {
    feedback.value = { key: row.key + "-config", text: error instanceof Error ? error.message : String(error), error: true };
    return;
  }

  const command = draft.command.trim();
  const args = parseArgs(draft.args);
  if (!command && args.length) {
    feedback.value = { key: row.key + "-config", text: "填写启动参数前先指定命令。", error: true };
    return;
  }

  void run(row.key + "-config", async () => {
    await props.saveOverrides(row.targetKey, { command: command || null, args, env });
    draft.dirty = false;
  }, command || args.length || Object.keys(env).length
    ? "已保存启动配置，下次启动时生效"
    : "已恢复默认启动方式");
}

/** 恢复默认就是扫描出来的启动方式，不是把输入框清空。 */
function resetOverrides(row: TargetRow) {
  const draft = drafts[row.key];
  void run(row.key + "-config", async () => {
    await props.saveOverrides(row.targetKey, { command: null, args: [], env: {} });
    draft.dirty = false;
  }, "已恢复扫描默认的启动方式");
}
</script>

<template>
  <LauncherDialog :title="app.title + '设置'" :subtitle="app.rel_dir" @close="emit('close')">
    <form v-if="app.has_backend" class="setting-group" @submit.prevent="updatePort">
      <label for="app-backend-port">后端端口</label>
      <p class="meta">{{ live ? '停止应用后可修改端口。' : '写入 conf/router.yaml，下次启动时生效。' }}</p>
      <div class="input-action">
        <input id="app-backend-port" v-model="port" class="input mono" inputmode="numeric" :disabled="live || !!saving" />
        <button class="btn btn--soft" :disabled="live || !!saving" type="submit">保存端口</button>
      </div>
      <p v-if="feedback?.key === 'port'" class="form-feedback" :class="{ 'form-feedback--error': feedback.error }" role="status">{{ feedback.text }}</p>
    </form>

    <section v-for="(row, index) in rows" :key="row.key" class="setting-group">
      <form class="setting-group" @submit.prevent="updateDomain(row)">
        <label :for="'app-domain-' + index">{{ row.role }}域名</label>
        <div class="input-action">
          <input :id="'app-domain-' + index" v-model="domains[row.targetKey]" class="input mono" :placeholder="'留空恢复默认 · ' + suffix" spellcheck="false" :disabled="!!saving" />
          <button class="btn btn--soft" :disabled="!!saving" type="submit">保存域名</button>
        </div>
        <p v-if="feedback?.key === row.targetKey" class="form-feedback" :class="{ 'form-feedback--error': feedback.error }" role="status">{{ feedback.text }}</p>
      </form>

      <div class="target-config">
        <button
          type="button"
          class="target-config__toggle"
          :aria-expanded="drafts[row.key].open"
          :aria-controls="'app-config-' + index"
          @click="toggle(row.key)"
        >
          <ChevronRight :size="15" class="target-config__chevron" :class="{ 'is-open': drafts[row.key].open }" />
          <span>{{ row.role }}启动配置</span>
          <span class="meta truncate" :title="effective(row.key)">{{ summary(row.key) }}</span>
          <span class="pill" :class="custom(row.key) ? 'pill--custom' : ''">{{ custom(row.key) ? '自定义' : '默认' }}</span>
        </button>

        <form v-if="drafts[row.key].open" :id="'app-config-' + index" class="target-config__body" @submit.prevent="updateOverrides(row)">
          <label :for="'app-command-' + index">命令</label>
          <input
            :id="'app-command-' + index"
            v-model="drafts[row.key].command"
            class="input mono"
            :placeholder="launchOf(row.key)?.default_command"
            spellcheck="false"
            :disabled="!!saving"
            @input="drafts[row.key].dirty = true"
          />

          <label :for="'app-args-' + index">启动参数</label>
          <input
            :id="'app-args-' + index"
            v-model="drafts[row.key].args"
            class="input mono"
            :placeholder="formatArgs(launchOf(row.key)?.default_args ?? [])"
            spellcheck="false"
            :disabled="!!saving"
            @input="drafts[row.key].dirty = true"
          />
          <p class="meta">按空格拆分成参数，含空格的参数用引号包住。</p>

          <label :for="'app-env-' + index">环境变量</label>
          <textarea
            :id="'app-env-' + index"
            v-model="drafts[row.key].env"
            class="input mono target-config__env"
            placeholder="KEY=VALUE，每行一条，例如&#10;NUXT_API_ORIGIN=http://127.0.0.1:8003"
            spellcheck="false"
            :disabled="!!saving"
            @input="drafts[row.key].dirty = true"
          ></textarea>

          <p class="target-config__resolved" :class="{ 'target-config__resolved--error': !launchOf(row.key)?.ready }">
            {{ launchOf(row.key)?.ready === false ? '无法启动：' : '实际执行：' }}{{ effective(row.key) || '读取中…' }}
          </p>

          <div class="input-action">
            <button class="btn btn--soft" :disabled="!!saving" type="submit">保存启动配置</button>
            <button
              class="btn btn--ghost"
              type="button"
              :disabled="!!saving || (!custom(row.key) && !drafts[row.key].dirty)"
              :title="'恢复扫描默认：' + (launchOf(row.key)?.default_command ?? '') + ' ' + formatArgs(launchOf(row.key)?.default_args ?? [])"
              @click="resetOverrides(row)"
            >
              <RotateCcw :size="15" />恢复默认
            </button>
          </div>
          <p v-if="feedback?.key === row.key + '-config'" class="form-feedback" :class="{ 'form-feedback--error': feedback.error }" role="status">{{ feedback.text }}</p>
        </form>
      </div>
    </section>

    <p v-for="warning in app.warnings" :key="warning" class="form-feedback form-feedback--error">{{ warning }}</p>
    <p v-if="feedback?.key === 'workspace'" class="form-feedback" :class="{ 'form-feedback--error': feedback.error }" role="status">{{ feedback.text }}</p>

    <template #footer="{ close }">
      <div v-if="inWorkspace" class="dialog-actions">
        <button class="btn btn--ghost btn--danger" :disabled="!!saving" @click="run('workspace', remove, '')"><Trash2 :size="16" />移出</button>
        <button class="btn btn--icon" :disabled="!canMoveUp || !!saving" aria-label="向前移动" title="向前移动" @click="run('workspace', () => move(-1), '已向前移动')"><ArrowUp :size="16" /></button>
        <button class="btn btn--icon" :disabled="!canMoveDown || !!saving" aria-label="向后移动" title="向后移动" @click="run('workspace', () => move(1), '已向后移动')"><ArrowDown :size="16" /></button>
      </div>
      <button class="btn" @click="close">完成</button>
    </template>
  </LauncherDialog>
</template>
