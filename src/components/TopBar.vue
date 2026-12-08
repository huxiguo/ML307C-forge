<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from "vue";
import AppIcon from "./AppIcon.vue";
import BrandMark from "./BrandMark.vue";
import type { DriverInfo, EngineStatus } from "../lib/types";

const props = defineProps<{
  engine: EngineStatus;
  driver: DriverInfo | null;
  isMock: boolean;
  version: string;
}>();

const emit = defineEmits<{
  "install-driver": [];
  "reveal-driver": [];
  "refresh-engine": [];
}>();

const driverOpen = ref(false);
const driverWrap = ref<HTMLDivElement | null>(null);

const engineTitle = computed(() => {
  if (props.engine.loaded) return props.engine.dllPath ?? "aboot.dll 已加载";
  return props.engine.error ?? "未找到 aboot.dll";
});

const driverPlatform = computed(() => {
  const platform = props.driver?.platform ?? "unknown";
  return platform === "unknown" ? "未知平台" : platform.toUpperCase();
});

function toggleDriver(): void {
  driverOpen.value = !driverOpen.value;
}

function onDocumentPointerDown(event: PointerEvent): void {
  if (!driverOpen.value) return;
  const target = event.target as Node | null;
  if (target && driverWrap.value && !driverWrap.value.contains(target)) driverOpen.value = false;
}

onMounted(() => document.addEventListener("pointerdown", onDocumentPointerDown));
onBeforeUnmount(() => document.removeEventListener("pointerdown", onDocumentPointerDown));
</script>

<template>
  <header class="topbar">
    <div class="brand">
      <span class="brand-mark"><BrandMark :size="40" /></span>
      <div class="brand-copy">
        <div class="brand-name">GB05 <em>FORGE</em></div>
        <div class="brand-sub">ABOOT 烧录工作台</div>
      </div>
    </div>

    <div class="topbar-spacer" />

    <div class="topbar-actions">
      <span v-if="isMock" class="mock-badge" title="当前运行在浏览器预览模式，烧录行为由模拟引擎提供">
        <span class="mock-dot" />
        浏览器预览 · 模拟引擎
      </span>

      <div ref="driverWrap" class="driver-wrap">
        <button
          type="button"
          class="btn btn-ghost btn-sm driver-btn"
          :class="{ active: driverOpen }"
          :title="driver?.installerPath ?? '未检测到驱动安装程序'"
          @click="toggleDriver"
        >
          <AppIcon name="drive" :size="16" />
          <span>驱动</span>
          <span class="driver-dot" :class="driver?.available ? 'ok' : 'bad'" />
        </button>
        <Transition name="pop">
          <div v-if="driverOpen" class="popover driver-popover">
            <div class="popover-head">
              <div>
                <b>USB 驱动</b>
                <span class="popover-sub">ASR MUSBSer 串口驱动</span>
              </div>
              <span class="chip" :class="driver?.available ? 'chip-success' : 'chip-danger'" >
                {{ driver?.available ? "可用" : "未找到" }}
              </span>
            </div>
            <div class="driver-meta">
              <span>平台</span>
              <b class="mono">{{ driverPlatform }}</b>
            </div>
            <div class="driver-path mono" :title="driver?.installerPath ?? ''">
              {{ driver?.installerPath ?? "未找到 DrvInstaller" }}
            </div>
            <div class="popover-actions">
              <button type="button" class="btn btn-primary btn-sm" @click="emit('install-driver')">
                <AppIcon name="wrench" :size="14" /> 安装驱动
              </button>
              <button type="button" class="btn btn-ghost btn-sm" @click="emit('reveal-driver')">
                <AppIcon name="folder" :size="14" /> 打开目录
              </button>
            </div>
            <p class="popover-hint">设备未被识别为串口时，请先安装驱动并重新插拔。</p>
          </div>
        </Transition>
      </div>

      <span class="topbar-divider" />

      <div class="engine-pill" :class="engine.loaded ? 'online' : 'offline'" :title="engineTitle">
        <span class="engine-dot" />
        <span class="engine-text">{{ engine.loaded ? "引擎就绪" : "引擎未加载" }}</span>
        <span class="engine-tag mono">{{ engine.loaded ? "ABOOT" : "OFFLINE" }}</span>
      </div>

      <button
        v-if="!engine.loaded"
        type="button"
        class="icon-btn"
        title="重新检测引擎"
        @click="emit('refresh-engine')"
      >
        <AppIcon name="refresh" :size="15" />
      </button>

      <span class="version-chip mono">v{{ version }}</span>
    </div>
  </header>
</template>
