<script setup lang="ts">
import { computed } from "vue";
import { Blocks, Box, Cpu, Layers3, Workflow } from "@lucide/vue";

const props = defineProps<{ id: string; small?: boolean }>();
const icons = [Layers3, Box, Workflow, Blocks, Cpu];
const palette = ["violet", "blue", "teal", "amber", "rose"];
const index = computed(() => {
  let hash = 0;
  for (const char of props.id) hash = (hash * 31 + char.charCodeAt(0)) >>> 0;
  return hash % icons.length;
});
</script>

<template>
  <span class="app-glyph" :class="['app-glyph--' + palette[index], { 'app-glyph--small': small }]" aria-hidden="true">
    <component :is="icons[index]" :size="small ? 16 : 21" :stroke-width="1.8" />
  </span>
</template>
