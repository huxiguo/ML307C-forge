<script setup lang="ts">
import { computed } from "vue";
import AppIcon from "./AppIcon.vue";
import { clampPercent, formatPercent, formatWeight } from "../lib/format";
import type { Device } from "../lib/types";

const props = defineProps<{
  device: Device;
  totalWeight: number;
  canEnable: boolean;
}>();

defineEmits<{ enable: [path: string] }>();

interface StatusMeta {
  label: string;
  tone: "pending" | "info" | "running" | "success" | "error" | "muted";
}

const statusMeta = computed<StatusMeta>(() => {
  const status = props.device.status.toUpperCase();
  if (status.startsWith("FAIL")) return { label: "失败", tone: "error" };
  switch (status) {
    case "CONNECTING":
      return { label: "连接中", tone: "pending" };
    case "ONLINE":
      return { label: "已连接", tone: "info" };
    case "RUNNING":
      return { label: "烧录中", tone: "running" };
    case "SUCCEEDED":
      return { label: "已完成", tone: "success" };
    case "OFFLINE":
      return { label: "已离线", tone: "muted" };
    default:
      return { label: props.device.status || "未知", tone: "muted" };
  }
});

const percent = computed(() => {
  if (props.totalWeight <= 0) return 0;
  return clampPercent((props.device.progress / props.totalWeight) * 100);
});

const running = computed(() => props.device.status === "RUNNING");

const showEnable = computed(
  () => props.canEnable && !props.device.enabled && props.device.status === "ONLINE",
);

const levelClass = computed(() => `level-${statusMeta.value.tone}`);
</script>

<template>
  <article class="device-card" :class="[levelClass, { running, succeeded: device.status === 'SUCCEEDED' }]">
    <span class="device-accent" />
    <div class="device-icon">
      <AppIcon name="usb" :size="17" />
      <span v-if="running" class="device-pulse" />
    </div>
    <div class="device-main">
      <div class="device-head">
        <span class="device-path mono">{{ device.path }}</span>
        <span class="device-order mono">#{{ String(device.order).padStart(2, "0") }}</span>
        <span class="status-chip" :class="statusMeta.tone"><i class="chip-dot" />{{ statusMeta.label }}</span>
        <span v-if="device.status === 'SUCCEEDED'" class="succeeded-mark">
          <AppIcon name="check" :size="12" />
        </span>
      </div>
      <div class="device-progress-row">
        <div class="device-bar">
          <div class="device-bar-fill" :style="{ width: `${percent}%` }" />
        </div>
        <span class="device-percent mono">{{ formatPercent(percent, 1) }}</span>
      </div>
      <div class="device-meta">
        <span class="device-location" :title="device.id">{{ device.id || "USB 下载口" }}</span>
        <span class="device-weight mono">{{ formatWeight(device.progress) }} / {{ formatWeight(totalWeight) }}</span>
      </div>
    </div>
    <div class="device-action">
      <button
        v-if="showEnable"
        type="button"
        class="btn btn-primary btn-xs"
        @click="$emit('enable', device.path)"
      >
        <AppIcon name="power" :size="12" /> 启用
      </button>
      <span v-else-if="running" class="device-live">
        <i class="live-dot" /> LIVE
      </span>
    </div>
  </article>
</template>
