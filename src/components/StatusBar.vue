<script setup lang="ts">
import { computed } from "vue";
import AppIcon from "./AppIcon.vue";
import { APP_VERSION } from "../lib/constants";
import { displayPath, ellipsisMiddle } from "../lib/format";
import type { DriverInfo, EngineStatus, PackagePreview } from "../lib/types";

const props = defineProps<{
  engine: EngineStatus;
  driver: DriverInfo | null;
  preview: PackagePreview | null;
  isMock: boolean;
}>();

const dllLabel = computed(() => {
  if (props.engine.dllPath) return displayPath(props.engine.dllPath);
  return props.engine.error ?? "未找到 aboot.dll";
});

const driverLabel = computed(() => {
  if (!props.driver) return "检测中…";
  if (props.driver.installerPath) return displayPath(props.driver.installerPath);
  return props.driver.available ? "可用" : "未找到驱动";
});

const packageLabel = computed(() => displayPath(props.preview?.path) || "未选择固件包");
</script>

<template>
  <footer class="statusbar">
    <div class="status-left">
      <span class="status-item" :class="{ bad: !engine.loaded }" :title="dllLabel">
        <AppIcon name="chip" :size="12" />
        <span class="status-key">DLL</span>
        <span class="status-value mono">{{ ellipsisMiddle(dllLabel, 44) }}</span>
      </span>
      <span class="status-sep" />
      <span class="status-item" :title="driverLabel">
        <AppIcon name="drive" :size="12" />
        <span class="status-key">驱动</span>
        <span class="status-value mono">{{ ellipsisMiddle(driverLabel, 38) }}</span>
      </span>
    </div>
    <div class="status-right">
      <span class="status-item" :title="packageLabel">
        <AppIcon name="file" :size="12" />
        <span class="status-key">固件</span>
        <span class="status-value mono">{{ ellipsisMiddle(packageLabel, 56) }}</span>
      </span>
      <span class="status-sep" />
      <span class="status-build mono">
        {{ isMock ? "BROWSER PREVIEW" : "TAURI" }} · v{{ APP_VERSION }}
      </span>
    </div>
  </footer>
</template>
