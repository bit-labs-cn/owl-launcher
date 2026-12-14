<script setup lang="ts">
import { computed } from "vue";
import { ArrowUpRight, GripVertical, Play, RefreshCw, Settings2, SlidersHorizontal, Square, Terminal } from "@lucide/vue";
import { isLiveState } from "../proc-state";
import type { OwlApp, TargetLaunch, TargetRow } from "../types";
import AppGlyph from "./AppGlyph.vue";

type Action = "start" | "stop" | "restart";

const props = defineProps<{
  app: OwlApp;
  rows: TargetRow[];
  live: boolean;
  pending?: Action;
  /** 按入口 key 记录的行内启停，避免同一应用的两行互相禁用。 */
  pendingTargets: Record<string, Action>;
  /** 每个入口当前的启动方式，用来在行内提示会执行什么。 */
  launches: Record<string, TargetLaunch>;
  disabled: boolean;
  activeLogKey: string;
}>();

const emit = defineEmits<{
  start: [];
  stop: [];
  restart: [];
  targetStart: [key: string];
  targetStop: [key: string];
  targetRestart: [key: string];
  targetConfigure: [key: string];
  configure: [];
  open: [domain: string];
  logs: [key: string];
  dragstart: [dragEvent: DragEvent];
}>();

/** 行内提示：鼠标停在这行能看到当前实际执行的命令行。 */
function launchTip(key: string) {
  const launch = props.launches[key];
  if (!launch) return "";
  return (launch.custom ? "自定义启动：" : "默认启动：") + launch.resolved;
}

function rowPending(key: string): Action | undefined {
  return props.pendingTargets[key];
}

/** 行内启停按钮的忙碌态：重启时把忙碌态留给重启按钮，避免两个按钮同时转圈。 */
function rowToggling(key: string) {
  const action = rowPending(key);
  return action === "start" || action === "stop";
}

/** 整应用的启停或正在进行，就锁住整张卡片的行内按钮，避免同一入口被两条指令抢。 */
function rowDisabled(row: TargetRow) {
  return props.disabled || !!props.pending || !!rowPending(row.key);
}

/** 本卡片里有任意一行在启停时，整应用按钮也要让路。 */
const targetBusy = computed(() => props.pendingTargets && Object.keys(props.pendingTargets).some(key => key.startsWith(props.app.id + "::")));

function toggleRow(row: TargetRow) {
  if (isLiveState(row.state)) emit("targetStop", row.key);
  else emit("targetStart", row.key);
}

function toggleHint(row: TargetRow) {
  return (isLiveState(row.state) ? "停止" : "启动") + row.role;
}
</script>

<template>
  <article class="ws-card">
    <header class="ws-card__head">
      <AppGlyph :id="app.id" />
      <div class="ws-card__title">
        <h3 class="truncate" :title="app.title">{{ app.title }}</h3>
        <p class="meta mono truncate" :title="app.rel_dir">{{ app.rel_dir }}</p>
      </div>
      <div class="ws-card__actions">
        <button
          class="btn btn--compact ws-card__power"
          :class="live ? 'btn--stop' : 'btn--soft'"
          :disabled="disabled || !!pending || targetBusy"
          :aria-label="(live ? '停止 ' : '启动 ') + app.title"
          @click="live ? emit('stop') : emit('start')"
        >
          <span v-if="pending" class="spinner" aria-hidden="true"></span>
          <Square v-else-if="live" :size="13" />
          <Play v-else :size="13" />
          {{ pending === "start" ? "启动中" : pending === "stop" ? "停止中" : pending === "restart" ? "重启中" : live ? "停止" : "启动" }}
        </button>
        <button
          class="btn btn--icon btn--ghost ws-card__restart"
          :disabled="disabled || !!pending || targetBusy"
          :aria-label="'重启 ' + app.title"
          title="重启"
          @click="emit('restart')"
        >
          <span v-if="pending === 'restart'" class="spinner" aria-hidden="true"></span>
          <RefreshCw v-else :size="16" />
        </button>
        <button class="btn btn--icon btn--ghost" :aria-label="'配置 ' + app.title" title="应用配置" @click="emit('configure')">
          <Settings2 :size="17" />
        </button>
        <span
          v-if="!disabled"
          class="drag-handle"
          draggable="true"
          aria-hidden="true"
          title="拖动排序"
          @dragstart.stop="emit('dragstart', $event)"
        ><GripVertical :size="16" /></span>
      </div>
    </header>

    <div class="targets">
      <div v-for="row in rows" :key="row.key" class="target">
        <div class="target__main">
          <div class="target__name" :title="launchTip(row.key)">
            <span>{{ row.role }}</span>
            <span v-if="row.port" class="target__port mono">:{{ row.port }}</span>
          </div>
          <a
            v-if="row.domain"
            class="target__domain mono"
            :href="'http://' + row.domain"
            :title="row.domain"
            @click.prevent="emit('open', row.domain)"
          ><span class="truncate">{{ row.domain }}</span><ArrowUpRight :size="12" /></a>
          <span v-else class="meta">未配置域名</span>
        </div>

        <span class="pill" :class="'pill--' + row.state" :title="row.detail">
          <span class="status-dot"></span>{{ row.stateText }}
        </span>

        <div class="target__actions">
          <button
            class="btn btn--icon btn--ghost target__action"
            :class="isLiveState(row.state) ? 'target__action--stop' : 'target__action--start'"
            :disabled="rowDisabled(row)"
            :aria-label="(isLiveState(row.state) ? '停止 ' : '启动 ') + app.title + ' ' + row.role"
            :title="toggleHint(row)"
            @click="toggleRow(row)"
          >
            <span v-if="rowToggling(row.key)" class="spinner" aria-hidden="true"></span>
            <Square v-else-if="isLiveState(row.state)" :size="13" />
            <Play v-else :size="13" />
          </button>
          <button
            class="btn btn--icon btn--ghost target__action"
            :disabled="rowDisabled(row) || !isLiveState(row.state)"
            :aria-label="'重启 ' + app.title + ' ' + row.role"
            :title="isLiveState(row.state) ? '重启' + row.role : row.role + '未运行，无需重启'"
            @click="emit('targetRestart', row.key)"
          >
            <span v-if="rowPending(row.key) === 'restart'" class="spinner" aria-hidden="true"></span>
            <RefreshCw v-else :size="13" />
          </button>
          <button
            class="btn btn--icon btn--ghost target__action"
            :aria-label="'配置 ' + app.title + ' ' + row.role + ' 启动参数'"
            :title="launchTip(row.key) || '配置启动参数'"
            @click="emit('targetConfigure', row.key)"
          ><SlidersHorizontal :size="13" /></button>
          <button
            class="btn btn--icon btn--ghost target__action target__logs"
            :class="{ 'is-active': row.key === activeLogKey }"
            :aria-label="'查看 ' + app.title + ' ' + row.role + '日志'"
            title="查看日志"
            @click="emit('logs', row.key)"
          ><Terminal :size="15" /></button>
        </div>
        <p v-if="row.state === 'failed' && row.detail !== row.stateText" class="target__error">{{ row.detail }}</p>
      </div>
      <p v-if="!rows.length" class="meta target__empty">没有可启动的服务</p>
    </div>

    <p v-for="warning in app.warnings" :key="warning" class="ws-card__warning">{{ warning }}</p>
  </article>
</template>
