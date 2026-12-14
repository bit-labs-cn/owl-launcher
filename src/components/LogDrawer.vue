<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { ArrowDownToLine, ChevronDown, ChevronUp, Maximize2, Minimize2, Search, Terminal, Trash2 } from "@lucide/vue";
import type { LogLine } from "../types";

const props = defineProps<{
  tabs: { key: string; label: string }[];
  activeKey: string;
  lines: LogLine[];
  visible: boolean;
}>();
const emit = defineEmits<{
  select: [key: string];
  clear: [key: string];
  toggle: [];
}>();

const MIN_HEIGHT = 117;
const LOG_HEAD_HEIGHT = 44;
const HEIGHT_STORAGE_KEY = "owl-launcher:log-drawer-height";

const body = ref<HTMLElement | null>(null);
const tabsBar = ref<HTMLElement | null>(null);
const contentEl = ref<HTMLElement | null>(null);
const autoScroll = ref(true);
const expanded = ref(false);
const resizing = ref(false);
const viewportHeight = ref(window.innerHeight);
const height = ref<number | null>(readStoredHeight());
const query = ref("");
const filteredLines = computed(() => {
  const needle = query.value.trim().toLowerCase();
  return needle ? props.lines.filter(line => line.text.toLowerCase().includes(needle)) : props.lines;
});

watch(
  () => [props.visible, props.activeKey, filteredLines.value[filteredLines.value.length - 1]?.seq, autoScroll.value],
  () => {
    if (props.visible && autoScroll.value && body.value) {
      body.value.scrollTop = body.value.scrollHeight;
    }
  },
  { flush: "post" }
);

function focusTab(event: KeyboardEvent, index: number) {
  const size = props.tabs.length;
  const next = {
    ArrowLeft: (index + size - 1) % size,
    ArrowRight: (index + 1) % size,
    Home: 0,
    End: size - 1
  }[event.key];

  if (next === undefined) return;
  event.preventDefault();
  emit("select", props.tabs[next].key);
  void nextTick(() => tabsBar.value?.querySelectorAll("button")[next]?.focus());
}

watch(
  () => [props.visible, props.activeKey],
  () => tabsBar.value?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest", inline: "nearest" }),
  { flush: "post" }
);

/**
 * 拖动顶边调整日志高度：用 pointer capture 让指针移出把手后仍能继续跟手，
 * 放手后把高度写进 localStorage 以便下次启动沿用，双击把手则恢复默认高度。
 */
const defaultHeight = computed(() => clampHeight(Math.round(viewportHeight.value * 0.21)));
const maxHeight = computed(() => clampHeight(viewportHeight.value));
const currentHeight = computed(() => (height.value === null ? defaultHeight.value : clampHeight(height.value)));
const contentStyle = computed(() => (expanded.value ? undefined : { height: currentHeight.value + "px" }));

let resizeStartY = 0;
let resizeStartHeight = 0;

function clampHeight(value: number) {
  const max = Math.max(MIN_HEIGHT, Math.round(viewportHeight.value * 0.8) - LOG_HEAD_HEIGHT);
  return Math.min(Math.max(Math.round(value), MIN_HEIGHT), max);
}

function readStoredHeight() {
  try {
    const stored = Number.parseInt(window.localStorage.getItem(HEIGHT_STORAGE_KEY) ?? "", 10);
    return Number.isFinite(stored) && stored >= MIN_HEIGHT ? stored : null;
  } catch {
    return null;
  }
}

function writeStoredHeight(value: number | null) {
  try {
    if (value === null) window.localStorage.removeItem(HEIGHT_STORAGE_KEY);
    else window.localStorage.setItem(HEIGHT_STORAGE_KEY, String(value));
  } catch {
    // 存储不可用时只保留本次会话内的高度。
  }
}

function startResize(event: PointerEvent) {
  if (event.button !== 0 || !contentEl.value) return;

  event.preventDefault();
  resizeStartY = event.clientY;
  resizeStartHeight = contentEl.value.getBoundingClientRect().height;
  height.value = clampHeight(resizeStartHeight);
  expanded.value = false;
  resizing.value = true;
  (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
}

function moveResize(event: PointerEvent) {
  if (!resizing.value) return;
  height.value = clampHeight(resizeStartHeight + resizeStartY - event.clientY);
}

function stopResize(event: PointerEvent) {
  const handle = event.currentTarget as HTMLElement;
  if (handle.hasPointerCapture(event.pointerId)) handle.releasePointerCapture(event.pointerId);
  if (!resizing.value) return;

  resizing.value = false;
  writeStoredHeight(currentHeight.value);
}

function resetHeight() {
  height.value = null;
  expanded.value = false;
  writeStoredHeight(null);
}

function resizeByKey(event: KeyboardEvent) {
  const step = event.shiftKey ? 72 : 24;
  const next = event.key === "ArrowUp" ? currentHeight.value + step : event.key === "ArrowDown" ? currentHeight.value - step : undefined;
  if (next === undefined) return;

  event.preventDefault();
  height.value = clampHeight(next);
  expanded.value = false;
  writeStoredHeight(currentHeight.value);
}

function syncViewportHeight() {
  viewportHeight.value = window.innerHeight;
}

onMounted(() => window.addEventListener("resize", syncViewportHeight));
onUnmounted(() => window.removeEventListener("resize", syncViewportHeight));
</script>

<template>
  <section class="log-drawer" :class="{ 'log-drawer--expanded': visible && expanded, 'log-drawer--resizing': resizing }" aria-label="运行日志">
    <div
      v-if="visible"
      class="log-drawer__resizer"
      role="separator"
      aria-orientation="horizontal"
      :aria-label="'调整运行日志高度，当前 ' + currentHeight + ' 像素'"
      :aria-valuemin="MIN_HEIGHT"
      :aria-valuemax="maxHeight"
      :aria-valuenow="currentHeight"
      tabindex="0"
      title="拖动调整日志高度，双击恢复默认"
      @pointerdown="startResize"
      @pointermove="moveResize"
      @pointerup="stopResize"
      @pointercancel="stopResize"
      @dblclick="resetHeight"
      @keydown="resizeByKey"
    ></div>
    <header class="log-drawer__head">
      <button class="log-drawer__toggle" :aria-expanded="visible" aria-controls="launcher-console" @click="emit('toggle')">
        <span class="log-drawer__mark"><Terminal :size="16" /></span>
        <span>运行日志</span>
        <kbd>Ctrl J</kbd>
      </button>
      <div class="log-drawer__tools">
        <template v-if="visible">
          <div class="log-search">
            <Search :size="14" aria-hidden="true" />
            <input v-model="query" aria-label="筛选日志" placeholder="筛选日志" spellcheck="false" />
          </div>
          <button class="btn btn--compact btn--console" :class="{ 'is-active': autoScroll }" :aria-pressed="autoScroll" @click="autoScroll = !autoScroll">
            <ArrowDownToLine :size="14" />自动滚动
          </button>
          <button class="btn btn--icon btn--console" :disabled="!lines.length" aria-label="清空当前日志" title="清空当前日志" @click="emit('clear', activeKey)"><Trash2 :size="15" /></button>
          <button class="btn btn--icon btn--console" :aria-label="expanded ? '还原日志高度' : '放大日志'" :title="expanded ? '还原日志高度' : '放大日志'" @click="expanded = !expanded">
            <Minimize2 v-if="expanded" :size="15" /><Maximize2 v-else :size="15" />
          </button>
        </template>
        <button class="btn btn--icon btn--console" :aria-expanded="visible" aria-controls="launcher-console" :aria-label="visible ? '收起日志' : '展开日志'" :title="visible ? '收起日志' : '展开日志'" @click="emit('toggle')">
          <ChevronDown v-if="visible" :size="18" /><ChevronUp v-else :size="18" />
        </button>
      </div>
    </header>

    <div v-if="visible" id="launcher-console" ref="contentEl" class="log-drawer__content" :style="contentStyle">
      <div v-if="tabs.length" ref="tabsBar" class="log-tabs" role="tablist" aria-label="服务日志">
        <button
          v-for="(tab, index) in tabs"
          :id="'log-tab-' + index"
          :key="tab.key"
          type="button"
          role="tab"
          :aria-selected="tab.key === activeKey"
          aria-controls="launcher-log-body"
          :tabindex="tab.key === activeKey ? 0 : -1"
          class="log-tab"
          @click="emit('select', tab.key)"
          @keydown="focusTab($event, index)"
        >{{ tab.label }}</button>
      </div>
      <div
        id="launcher-log-body"
        ref="body"
        class="log-body"
        :role="tabs.length ? 'tabpanel' : undefined"
        :aria-labelledby="tabs.length ? 'log-tab-' + tabs.findIndex(tab => tab.key === activeKey) : undefined"
        tabindex="0"
      >
        <p v-if="!filteredLines.length" class="log-empty">
          {{ !activeKey ? '把应用加入工作空间，即可查看服务日志。' : lines.length ? '没有匹配的日志。' : '等待服务输出日志…' }}
        </p>
        <p v-for="line in filteredLines" :key="line.seq" class="log-line" :class="{ 'log-line--err': line.stream === 'stderr' }">
          <span class="log-line__seq" aria-hidden="true">{{ line.seq }}</span><span>{{ line.text }}</span>
        </p>
      </div>
    </div>
  </section>
</template>
