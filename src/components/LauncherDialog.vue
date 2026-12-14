<script setup lang="ts">
import { onMounted, ref } from "vue";
import { X } from "@lucide/vue";

defineProps<{ title: string; subtitle?: string }>();
const emit = defineEmits<{ close: [] }>();
const dialog = ref<HTMLDialogElement | null>(null);

onMounted(() => dialog.value?.showModal());

function close() {
  dialog.value?.close();
}
</script>

<template>
  <Teleport to="body">
    <dialog ref="dialog" class="launcher-dialog" aria-labelledby="launcher-dialog-title" @cancel.prevent @close="emit('close')">
      <header class="launcher-dialog__head">
        <div>
          <h2 id="launcher-dialog-title">{{ title }}</h2>
          <p v-if="subtitle" class="meta">{{ subtitle }}</p>
        </div>
        <button class="btn btn--icon btn--ghost" type="button" aria-label="关闭设置" title="关闭设置" @click="close">
          <X :size="19" />
        </button>
      </header>
      <div class="launcher-dialog__body"><slot /></div>
      <footer v-if="$slots.footer" class="launcher-dialog__foot">
        <slot name="footer" :close="close" />
      </footer>
    </dialog>
  </Teleport>
</template>
