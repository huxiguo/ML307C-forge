<script setup lang="ts">
import AppIcon from "./components/AppIcon.vue";
import BrandMark from "./components/BrandMark.vue";
import FlashStage from "./components/FlashStage.vue";
import InspectTabs from "./components/InspectTabs.vue";
import LogConsole from "./components/LogConsole.vue";
import OptionsCard from "./components/OptionsCard.vue";
import PackageCard from "./components/PackageCard.vue";
import StatusBar from "./components/StatusBar.vue";
import ToastStack from "./components/ToastStack.vue";
import TopBar from "./components/TopBar.vue";
import { APP_VERSION } from "./lib/constants";
import { useForge } from "./lib/useForge";

const {
  phase,
  engine,
  engineChecked,
  engineReady,
  driver,
  preview,
  selectedGroups,
  devices,
  logs,
  toasts,
  errorMessage,
  elapsedMs,
  options,
  dragActive,
  isMock,
  isRunning,
  appBusy,
  selectedSteps,
  selectedWeightValue,
  selectedBytes,
  progress,
  dismissToast,
  handleClearLogs,
  handleExportLog,
  handleChoosePackage,
  handleClearPackage,
  handleStart,
  handleStop,
  handleRestart,
  handleEnableDevice,
  handleToggleGroup,
  handleSaveTrainings,
  handleInstallDriver,
  handleRevealDriver,
  loadEngineStatus,
  openPackageFromPath,
} = useForge();

/*
 * 开发构建（vite dev）专用自动化句柄：端到端自检脚本可通过 WebView2 CDP
 * 驱动真实 Tauri bridge 走完整流程。生产构建中 import.meta.env.DEV 为 false，
 * 该对象不会存在。
 */
if (import.meta.env.DEV) {
  (window as Window & { __gb05Dev?: unknown }).__gb05Dev = {
    openPackageFromPath,
    handleStart,
    handleStop,
    handleChoosePackage,
    handleClearPackage,
  };
}
</script>

<template>
  <div class="app" :class="{ 'log-hidden': !options.displayLog, 'is-dragging': dragActive }">
    <div class="app-bg" aria-hidden="true">
      <span class="bg-grid" />
      <span class="bg-glow glow-amber" />
      <span class="bg-glow glow-cyan" />
      <span class="bg-ember ember-a" />
      <span class="bg-ember ember-b" />
    </div>

    <TopBar
      :engine="engine"
      :driver="driver"
      :is-mock="isMock"
      :version="APP_VERSION"
      @install-driver="handleInstallDriver"
      @reveal-driver="handleRevealDriver"
      @refresh-engine="loadEngineStatus(true)"
    />

    <div v-if="engineChecked && !engineReady" class="engine-banner">
      <span class="banner-icon"><AppIcon name="alert-triangle" :size="16" /></span>
      <div class="banner-copy">
        <b>引擎未加载 · 无法开始烧录</b>
        <span>{{ engine.error ?? "未找到 aboot.dll，请确认安装目录或设置 GB05_ABOOT_DLL 环境变量。" }}</span>
      </div>
      <button type="button" class="btn btn-ghost btn-sm" @click="loadEngineStatus(true)">
        <AppIcon name="refresh" :size="14" /> 重新检测
      </button>
    </div>

    <main class="workbench">
      <aside class="sidebar">
        <PackageCard
          :preview="preview"
          :loading="phase === 'loading-package'"
          :busy="appBusy"
          :selected-steps="selectedSteps"
          :selected-weight="selectedWeightValue"
          @choose="handleChoosePackage"
          @clear="handleClearPackage"
        />
        <OptionsCard v-model="options" :disabled="isRunning" />
      </aside>

      <section class="main-panel">
        <FlashStage
          :preview="preview"
          :phase="phase"
          :engine-loaded="engineReady"
          :devices="devices"
          :selected-steps="selectedSteps"
          :selected-weight="selectedWeightValue"
          :progress="progress"
          :elapsed-ms="elapsedMs"
          :auto-enable="options.usbAutoEnable"
          :production-mode="options.productionMode"
          :error-message="errorMessage"
          @choose="handleChoosePackage"
          @start="handleStart"
          @stop="handleStop"
          @restart="handleRestart"
          @enable-device="handleEnableDevice"
          @save-trainings="handleSaveTrainings"
        />
        <InspectTabs
          :preview="preview"
          :production-mode="options.productionMode"
          :selected-groups="selectedGroups"
          :selected-steps="selectedSteps"
          :selected-weight="selectedWeightValue"
          :selected-image-bytes="selectedBytes"
          @toggle-group="handleToggleGroup"
        />
      </section>
    </main>

    <div v-if="options.displayLog" class="log-slot">
      <LogConsole
        :logs="logs"
        :phase="phase"
        @export="handleExportLog"
        @clear="handleClearLogs"
      />
    </div>
    <div v-else class="log-collapsed">
      <button type="button" class="btn btn-quiet btn-xs" @click="options.displayLog = true">
        <AppIcon name="terminal" :size="14" /> 显示日志控制台
      </button>
      <span class="log-collapsed-count mono">{{ logs.length }} 行日志已保留</span>
    </div>

    <StatusBar :engine="engine" :driver="driver" :preview="preview" :is-mock="isMock" />

    <Transition name="overlay">
      <div v-if="dragActive" class="drop-overlay">
        <div class="drop-overlay-card">
          <BrandMark :size="58" />
          <b>松开以载入固件包</b>
          <p>ASR Aboot 固件 ZIP · 载入后自动解析烧录清单与分区布局</p>
          <span class="drop-overlay-ext mono">.ZIP</span>
        </div>
      </div>
    </Transition>

    <ToastStack :toasts="toasts" @dismiss="dismissToast" />
  </div>
</template>
