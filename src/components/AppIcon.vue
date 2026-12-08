<script setup lang="ts">
import { computed } from "vue";
import { ICONS } from "../lib/icons";

const props = withDefaults(
  defineProps<{
    name: string;
    size?: number;
    strokeWidth?: number;
  }>(),
  { size: 18, strokeWidth: 1.7 },
);

const icon = computed(() => ICONS[props.name] ?? ICONS.dot);
</script>

<template>
  <svg
    class="icon"
    :width="size"
    :height="size"
    viewBox="0 0 24 24"
    :fill="icon.filled ? 'currentColor' : 'none'"
    stroke="currentColor"
    :stroke-width="icon.filled ? 0 : strokeWidth"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
    v-html="icon.body"
  />
</template>
