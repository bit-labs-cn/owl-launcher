<script setup lang="ts">
import { Plus, Settings2 } from "@lucide/vue";
import type { OwlApp } from "../types";
import AppGlyph from "./AppGlyph.vue";

defineProps<{ app: OwlApp; disabled: boolean }>();
const emit = defineEmits<{
  add: [];
  configure: [];
  dragstart: [dragEvent: DragEvent];
}>();
</script>

<template>
  <article class="discovery" :draggable="!disabled" @dragstart="emit('dragstart', $event)">
    <AppGlyph :id="app.id" small />
    <div class="discovery__main">
      <h3 class="truncate" :title="app.title">{{ app.title }}</h3>
      <p class="discovery__dir mono truncate" :title="app.rel_dir">{{ app.rel_dir }}</p>
      <p class="discovery__roles truncate">
        {{ app.has_backend ? '后端' : '' }}<span v-if="app.backend_port"> :{{ app.backend_port }}</span>
        <template v-for="front in app.fronts" :key="front.key"> · {{ front.role }}</template>
      </p>
    </div>
    <div class="discovery__actions">
      <button
        v-if="app.has_backend"
        class="btn btn--icon btn--ghost discovery__settings"
        :disabled="disabled"
        :aria-label="'配置 ' + app.title"
        title="应用配置"
        @click="emit('configure')"
      ><Settings2 :size="15" /></button>
      <button
        class="btn btn--icon discovery__add"
        :disabled="disabled"
        :aria-label="'加入 ' + app.title"
        title="加入工作空间"
        @click="emit('add')"
      ><Plus :size="17" /></button>
    </div>
  </article>
</template>
