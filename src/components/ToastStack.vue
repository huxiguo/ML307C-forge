<script setup lang="ts">
import AppIcon from "./AppIcon.vue";
import type { ToastItem } from "../lib/types";

defineProps<{ toasts: ToastItem[] }>();
defineEmits<{ dismiss: [id: number] }>();

const icons: Record<ToastItem["kind"], string> = {
  success: "check",
  error: "alert-triangle",
  info: "info",
};
</script>

<template>
  <TransitionGroup name="toast" tag="div" class="toast-stack">
    <div v-for="toast in toasts" :key="toast.id" class="toast" :class="toast.kind" role="status">
      <span class="toast-icon"><AppIcon :name="icons[toast.kind]" :size="16" /></span>
      <div class="toast-body">
        <b>{{ toast.title }}</b>
        <p v-if="toast.detail">{{ toast.detail }}</p>
      </div>
      <button class="toast-close" type="button" aria-label="关闭提示" @click="$emit('dismiss', toast.id)">
        <AppIcon name="x" :size="13" />
      </button>
    </div>
  </TransitionGroup>
</template>
