/**
 * GB05 Forge 工作台状态机（组合式函数）。
 *
 * 负责：固件包载入、烧录状态机、引擎事件分发、设备合并、日志缓冲、
 * Toast、设置映射、拖拽 / 快捷键、演示模式（?demo=ready|running）。
 * App.vue 只负责布局与组件接线，保持轻量。
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { bridge } from "./bridge";
import {
  buildDisabledGroups,
  defaultSelectedGroups,
  selectedImageBytes,
  selectedStepCount,
  selectedWeight,
} from "./commands";
import { MAX_LOG_LINES, PRODUCTION_HINT } from "./constants";
import { buildDeviceIdConfig, DEVICE_ID_SERIAL_MAX } from "./device-id";
import {
  formatBytes,
  formatClock,
  formatDuration,
  sleep,
  toErrorMessage,
} from "./format";
import { inferLogLevel, logsToText, splitLogLines, splitTimePrefix } from "./log-utils";
import type {
  DemoDebugState,
  Device,
  DeviceEventPayload,
  DriverInfo,
  EngineEvent,
  EngineStatus,
  LogEntry,
  PackagePreview,
  Phase,
  StartOptions,
  ToastItem,
  ToastKind,
  UiOptions,
} from "./types";

export function useForge() {
  /* ------------------------------ 状态 ------------------------------ */

  const phase = ref<Phase>("idle");
  const engine = ref<EngineStatus>({ loaded: false, enginePath: null, error: null });
  const engineChecked = ref(false);
  const driver = ref<DriverInfo | null>(null);
  const preview = ref<PackagePreview | null>(null);
  const selectedGroups = ref<string[]>([]);
  const devices = ref<Device[]>([]);
  const logs = ref<LogEntry[]>([]);
  const toasts = ref<ToastItem[]>([]);
  const errorMessage = ref<string | null>(null);
  const elapsedMs = ref(0);
  const trainings = ref<unknown[] | null>(null);
  const dragActive = ref(false);

  const options = ref<UiOptions>({
    productionMode: false,
    usbOnly: true,
    usbAutoEnable: true,
    atFallback: false,
    completion: "none",
    baudRate: 115200,
    displayLog: true,
    saveLog: false,
    enableOnce: false,
    dumpEnable: false,
    deviceIdPrefix: `${String(new Date().getFullYear() % 100).padStart(2, "0")}0001`,
    deviceIdSegments: [
      {
        port: "",
        start: "000000",
        end: String(DEVICE_ID_SERIAL_MAX),
      },
    ],
  });

  const isMock = bridge.isMockMode;
  let logSeq = 0;
  let toastSeq = 0;
  let elapsedTimer: number | null = null;
  let elapsedStartedAt = 0;
  let autoSaveDone = false;
  let awaitingTrainings = false;
  let dragDepth = 0;
  const unsubscribers: Array<() => void> = [];

  /* ---------------------------- 计算属性 ---------------------------- */

  const isRunning = computed(
    () =>
      phase.value === "starting" ||
      phase.value === "waiting-device" ||
      phase.value === "flashing",
  );

  const appBusy = computed(() => isRunning.value || phase.value === "loading-package");

  const selectedSteps = computed(() =>
    preview.value
      ? selectedStepCount(preview.value.commands, selectedGroups.value, options.value.productionMode)
      : 0,
  );

  const selectedWeightValue = computed(() =>
    preview.value
      ? selectedWeight(preview.value.commands, selectedGroups.value, options.value.productionMode)
      : 0,
  );

  const selectedBytes = computed(() =>
    preview.value
      ? selectedImageBytes(preview.value.commands, selectedGroups.value, options.value.productionMode)
      : 0,
  );

  const engineReady = computed(() => engine.value.loaded);

  /* ------------------------------ Toast ----------------------------- */

  function pushToast(kind: ToastKind, title: string, detail?: string): void {
    toastSeq += 1;
    const id = toastSeq;
    toasts.value.push({ id, kind, title, detail });
    window.setTimeout(() => dismissToast(id), kind === "error" ? 7200 : 4200);
  }

  function dismissToast(id: number): void {
    toasts.value = toasts.value.filter((toast) => toast.id !== id);
  }

  /* ------------------------------ 日志 ------------------------------ */

  function appendLog(message: string, locationInfo = ""): void {
    for (const rawLine of splitLogLines(message)) {
      const { time, rest } = splitTimePrefix(rawLine);
      const text = rest.trimEnd();
      if (!text) continue;
      logSeq += 1;
      logs.value.push({
        id: logSeq,
        time: time ?? formatClock(),
        level: inferLogLevel(text),
        message: text,
        locationInfo,
      });
    }
    if (logs.value.length > MAX_LOG_LINES) {
      logs.value.splice(0, logs.value.length - MAX_LOG_LINES);
    }
  }

  function handleClearLogs(): void {
    logs.value = [];
  }

  async function handleExportLog(): Promise<void> {
    if (!logs.value.length) {
      pushToast("info", "暂无日志可导出");
      return;
    }
    try {
      const saved = await bridge.saveLog(logsToText(logs.value));
      if (saved) pushToast("success", "日志已导出", "gb05-forge.log");
    } catch (error) {
      pushToast("error", "导出日志失败", toErrorMessage(error));
    }
  }

  /* ---------------------------- 状态机事件 --------------------------- */

  function upsertDevice(payload: DeviceEventPayload): void {
    const id = payload.locationInfo || payload.path;
    const index = devices.value.findIndex((device) => device.id === id);
    const next: Device = {
      id,
      path: payload.path || "COM?",
      order: payload.order || index + 1,
      status: payload.status,
      enabled: payload.enabled,
      progress: payload.progress,
    };
    if (index >= 0) {
      const current = devices.value[index];
      devices.value[index] = {
        ...next,
        order: payload.order || current.order,
        progress: Math.max(current.progress, payload.progress),
        enabled: payload.enabled || current.enabled,
      };
    } else {
      devices.value.push(next);
    }
  }

  function stopElapsedTimer(): void {
    if (elapsedTimer !== null) {
      window.clearInterval(elapsedTimer);
      elapsedTimer = null;
    }
  }

  function startElapsedTimer(): void {
    stopElapsedTimer();
    elapsedStartedAt = performance.now();
    elapsedMs.value = 0;
    elapsedTimer = window.setInterval(() => {
      if (isRunning.value) elapsedMs.value = performance.now() - elapsedStartedAt;
    }, 120);
  }

  async function maybeAutoSaveLog(): Promise<void> {
    if (!options.value.saveLog || autoSaveDone) return;
    autoSaveDone = true;
    try {
      const saved = await bridge.saveLog(logsToText(logs.value));
      if (saved) pushToast("success", "日志已保存", "gb05-forge.log");
    } catch (error) {
      pushToast("error", "日志保存失败", toErrorMessage(error));
    }
  }

  function completeRun(): void {
    if (phase.value === "success") return;
    const done = devices.value.filter((device) => device.status.toUpperCase() === "SUCCEEDED").length;
    phase.value = "success";
    stopElapsedTimer();
    pushToast(
      "success",
      "烧录完成",
      `${done || devices.value.length || 1} 台设备 · ${formatDuration(elapsedMs.value)}`,
    );
    window.setTimeout(() => void maybeAutoSaveLog(), 700);
  }

  function handleEngineEvent(event: EngineEvent): void {
    switch (event.kind) {
      case "log": {
        appendLog(event.message, event.locationInfo);
        if (
          /all finished/i.test(event.message) &&
          ["starting", "waiting-device", "flashing"].includes(phase.value)
        ) {
          // Multi-device: only finish early when every device has already
          // reported SUCCEEDED (otherwise wait for the device-change events).
          const allDone =
            devices.value.length > 0 &&
            devices.value.every((device) => device.status.toUpperCase() === "SUCCEEDED");
          if (allDone || devices.value.length <= 1) completeRun();
        }
        break;
      }
      case "download-start": {
        if (phase.value === "starting") phase.value = "waiting-device";
        break;
      }
      case "download-stop": {
        if (["starting", "waiting-device", "flashing"].includes(phase.value)) {
          phase.value = "stopped";
          stopElapsedTimer();
        }
        break;
      }
      case "device-new": {
        upsertDevice(event.device);
        if (phase.value === "starting" || phase.value === "ready") phase.value = "waiting-device";
        break;
      }
      case "device-change": {
        upsertDevice(event.device);
        const status = event.device.status.toUpperCase();
        if (status === "RUNNING" && ["starting", "waiting-device"].includes(phase.value)) {
          phase.value = "flashing";
        }
        if (status.startsWith("FAILED")) {
          errorMessage.value = `设备 ${event.device.path} 烧录失败，请查看日志`;
          pushToast("error", "设备烧录失败", errorMessage.value);
          const failedAll = devices.value.every((device) =>
            device.status.toUpperCase().startsWith("FAILED"),
          );
          if (failedAll) {
            phase.value = "error";
            stopElapsedTimer();
          }
        }
        if (status === "SUCCEEDED" && devices.value.length > 0) {
          const allSucceeded = devices.value.every(
            (device) => device.status.toUpperCase() === "SUCCEEDED",
          );
          if (allSucceeded) completeRun();
        }
        // Mixed success/failure: once no device is still pending, surface the
        // failure instead of leaving the run stuck in the flashing phase.
        const statuses = devices.value.map((device) => device.status.toUpperCase());
        const anyPending = statuses.some(
          (value) => value === "ONLINE" || value === "CONNECTING" || value === "RUNNING",
        );
        if (
          !anyPending &&
          statuses.some((value) => value.startsWith("FAILED") || value === "OFFLINE") &&
          ["starting", "waiting-device", "flashing"].includes(phase.value)
        ) {
          errorMessage.value = "设备烧录失败或已断开，请查看日志";
          pushToast("error", "设备烧录失败", errorMessage.value);
          phase.value = "error";
          stopElapsedTimer();
        }
        break;
      }
      case "trainings": {
        trainings.value = event.trainings;
        appendLog(`training order received: ${JSON.stringify(event.trainings)}`);
        if (awaitingTrainings) void exportTrainings();
        break;
      }
      case "engine-down": {
        const wasRunning = isRunning.value;
        if (wasRunning) {
          phase.value = "error";
          errorMessage.value = "烧录引擎进程意外退出，请重新开始烧录。";
          stopElapsedTimer();
        }
        pushToast("error", "引擎进程已退出", "正在重新检测引擎状态…");
        void loadEngineStatus();
        break;
      }
      case "unknown":
      default:
        break;
    }
  }

  /* ---------------------------- 操作流程 ---------------------------- */

  function applyPreview(next: PackagePreview, silent = false): void {
    preview.value = next;
    selectedGroups.value = defaultSelectedGroups(next.commands, options.value.productionMode);
    devices.value = [];
    errorMessage.value = null;
    elapsedMs.value = 0;
    autoSaveDone = false;
    phase.value = "ready";
    appendLog(
      `loaded package: ${next.name} · ${next.commands.length} commands / ${next.partitions.length} partitions · ${formatBytes(next.sizeBytes)}`,
    );
    if (!silent) {
      pushToast("success", "固件包已载入", `${next.name} · ${formatBytes(next.sizeBytes)}`);
    }
  }

  async function handleChoosePackage(): Promise<void> {
    if (appBusy.value) return;
    const previous = preview.value;
    phase.value = "loading-package";
    try {
      const next = await bridge.openPackage();
      if (!next) {
        phase.value = previous ? "ready" : "idle";
        return;
      }
      applyPreview(next);
    } catch (error) {
      phase.value = previous ? "ready" : "error";
      errorMessage.value = toErrorMessage(error);
      pushToast("error", "载入固件包失败", errorMessage.value);
    }
  }

  function handleClearPackage(): void {
    if (appBusy.value) return;
    preview.value = null;
    selectedGroups.value = [];
    devices.value = [];
    elapsedMs.value = 0;
    errorMessage.value = null;
    phase.value = "idle";
    pushToast("info", "已移除固件包");
  }

  function buildStartOptions(): StartOptions {
    const deviceId = buildDeviceIdConfig(
      options.value.deviceIdPrefix,
      options.value.deviceIdSegments,
    ).config;
    const base: StartOptions = {
      baudRate: options.value.baudRate,
      usbOnly: options.value.usbOnly,
      usbAutoEnable: options.value.usbAutoEnable,
      enableOnce: options.value.enableOnce,
      productionMode: options.value.productionMode,
      atFallback: options.value.atFallback,
      reboot: options.value.completion === "reboot",
      autoBoot: options.value.completion === "boot",
      dumpEnable: options.value.dumpEnable,
      deviceId,
    };
    if (!options.value.productionMode && preview.value) {
      base.disabledGroups = buildDisabledGroups(preview.value.commands, selectedGroups.value);
    }
    return base;
  }

  async function handleStart(): Promise<void> {
    if (isRunning.value || appBusy.value) return;
    if (!preview.value) {
      pushToast("info", "请先选择固件包");
      return;
    }
    const idCheck = buildDeviceIdConfig(
      options.value.deviceIdPrefix,
      options.value.deviceIdSegments,
    );
    if (!idCheck.config) {
      pushToast("error", "设备编号配置不正确", idCheck.error);
      return;
    }
    if (!engine.value.loaded) {
      pushToast("error", "引擎未加载", engine.value.error ?? "请确认内置烧录引擎可用");
      return;
    }
    devices.value = [];
    errorMessage.value = null;
    trainings.value = null;
    autoSaveDone = false;
    phase.value = "starting";
    startElapsedTimer();
    try {
      await bridge.startDownload(buildStartOptions());
    } catch (error) {
      phase.value = "error";
      errorMessage.value = toErrorMessage(error);
      stopElapsedTimer();
      pushToast("error", "启动烧录失败", errorMessage.value);
    }
  }

  async function handleStop(): Promise<void> {
    if (!isRunning.value) return;
    try {
      await bridge.stopDownload();
    } catch (error) {
      pushToast("error", "停止烧录失败", toErrorMessage(error));
    }
    phase.value = "stopped";
    stopElapsedTimer();
    devices.value = devices.value.map((device) => ({
      ...device,
      status: "OFFLINE",
      enabled: false,
    }));
    pushToast("info", "烧录已停止", "设备已恢复离线状态");
  }

  async function handleRestart(): Promise<void> {
    devices.value = [];
    errorMessage.value = null;
    elapsedMs.value = 0;
    phase.value = "ready";
    await handleStart();
  }

  async function handleEnableDevice(path: string): Promise<void> {
    try {
      await bridge.enableDevice(path);
    } catch (error) {
      pushToast("error", `启用设备 ${path} 失败`, toErrorMessage(error));
    }
  }

  function handleToggleGroup(groupId: string): void {
    if (!preview.value || isRunning.value || options.value.productionMode) return;
    const next = new Set(selectedGroups.value);
    if (next.has(groupId)) next.delete(groupId);
    else next.add(groupId);
    selectedGroups.value = [...next].sort((a, b) => Number(a) - Number(b));
  }

  async function exportTrainings(): Promise<void> {
    if (!trainings.value) return;
    awaitingTrainings = false;
    try {
      const payload = {
        generatedAt: new Date().toISOString(),
        product: preview.value?.product ?? "",
        version: preview.value?.version ?? "",
        trainings: trainings.value,
      };
      const saved = await bridge.saveTextFile(
        JSON.stringify(payload, null, 2),
        "gb05-forge-trainings.json",
      );
      if (saved) pushToast("success", "设备顺序已保存", "gb05-forge-trainings.json");
    } catch (error) {
      pushToast("error", "保存设备顺序失败", toErrorMessage(error));
    }
  }

  async function handleSaveTrainings(): Promise<void> {
    if (trainings.value) {
      await exportTrainings();
      return;
    }
    awaitingTrainings = true;
    try {
      await bridge.getTrainings();
      pushToast("info", "正在获取设备顺序…");
    } catch (error) {
      awaitingTrainings = false;
      pushToast("error", "获取设备顺序失败", toErrorMessage(error));
    }
  }

  /* --------------------------- 引擎 / 驱动 --------------------------- */

  async function loadEngineStatus(report = false): Promise<void> {
    try {
      engine.value = await bridge.engineStatus();
      engineChecked.value = true;
      if (report && !engine.value.loaded) {
        pushToast("error", "引擎未加载", engine.value.error ?? "内置烧录引擎未启动");
      }
    } catch (error) {
      engine.value = { loaded: false, enginePath: null, error: toErrorMessage(error) };
      engineChecked.value = true;
    }
  }

  async function loadDriverInfo(): Promise<void> {
    try {
      driver.value = await bridge.driverInfo();
    } catch {
      driver.value = null;
    }
  }

  async function handleInstallDriver(): Promise<void> {
    if (!driver.value) return;
    try {
      const ok = await bridge.installDriver(driver.value);
      pushToast(
        ok ? "success" : "info",
        ok ? "已打开驱动安装程序" : "浏览器预览不支持安装驱动",
        ok ? undefined : "请在 Tauri 桌面端使用该功能",
      );
    } catch (error) {
      pushToast("error", "无法启动驱动安装", toErrorMessage(error));
    }
  }

  async function handleRevealDriver(): Promise<void> {
    if (!driver.value) return;
    try {
      const ok = await bridge.revealDriver(driver.value);
      if (!ok) pushToast("info", "浏览器预览不支持打开目录");
    } catch (error) {
      pushToast("error", "无法打开驱动目录", toErrorMessage(error));
    }
  }

  /* ------------------------------ 拖拽 ------------------------------ */

  function hasFiles(event: DragEvent): boolean {
    return Array.from(event.dataTransfer?.types ?? []).includes("Files");
  }

  function onDragEnter(event: DragEvent): void {
    if (!hasFiles(event)) return;
    event.preventDefault();
    dragDepth += 1;
    dragActive.value = true;
  }

  function onDragOver(event: DragEvent): void {
    if (!hasFiles(event)) return;
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = "copy";
  }

  function onDragLeave(event: DragEvent): void {
    if (!hasFiles(event)) return;
    event.preventDefault();
    dragDepth = Math.max(0, dragDepth - 1);
    if (dragDepth === 0) dragActive.value = false;
  }

  function onDrop(event: DragEvent): void {
    event.preventDefault();
    dragDepth = 0;
    dragActive.value = false;
    const file = event.dataTransfer?.files?.[0];
    if (!file) return;
    if (!/\.zip$/i.test(file.name)) {
      pushToast("info", "仅支持 ZIP 固件包", file.name);
      return;
    }
    void openDroppedFile(file);
  }

  async function openDroppedFile(file: File): Promise<void> {
    if (appBusy.value) return;
    const previous = preview.value;
    phase.value = "loading-package";
    try {
      const next = await bridge.openDroppedFile(file);
      applyPreview(next);
    } catch (error) {
      phase.value = previous ? "ready" : "error";
      errorMessage.value = toErrorMessage(error);
      pushToast("error", "载入拖入的固件包失败", errorMessage.value);
    }
  }

  async function openPackageFromPath(path: string): Promise<void> {
    if (appBusy.value) return;
    const previous = preview.value;
    phase.value = "loading-package";
    try {
      applyPreview(await bridge.openPackageAt(path));
    } catch (error) {
      phase.value = previous ? "ready" : "error";
      errorMessage.value = toErrorMessage(error);
      pushToast("error", "载入固件包失败", errorMessage.value);
    }
  }

  function onKeydown(event: KeyboardEvent): void {
    if (event.ctrlKey && event.key.toLowerCase() === "o") {
      event.preventDefault();
      void handleChoosePackage();
      return;
    }
    const target = event.target as HTMLElement | null;
    const typing =
      !!target &&
      (["INPUT", "TEXTAREA", "SELECT", "BUTTON"].includes(target.tagName) ||
        target.isContentEditable);
    if (typing) return;
    if (event.key === "Enter" && phase.value === "ready") {
      event.preventDefault();
      void handleStart();
    }
  }

  /* ------------------------------ Demo ------------------------------ */

  async function runDemo(): Promise<void> {
    const mode = bridge.demoMode();
    if (!mode) return;
    try {
      const demoPreview = await bridge.openPackage({ demo: true });
      if (!demoPreview) return;
      applyPreview(demoPreview, true);
      if (mode === "running") {
        await sleep(700);
        await handleStart();
      }
    } catch (error) {
      pushToast("error", "演示数据载入失败", toErrorMessage(error));
    }
  }

  /* ---------------------------- 生命周期 ---------------------------- */

  function publishDebugState(): void {
    if (!isMock) return;
    const target = window as Window & { __gb05?: DemoDebugState };
    target.__gb05 = {
      phase: phase.value,
      devices: devices.value.length,
      logs: logs.value.length,
    };
  }

  watch(
    () => options.value.productionMode,
    (productionMode) => {
      if (!preview.value) return;
      selectedGroups.value = defaultSelectedGroups(preview.value.commands, productionMode);
      pushToast(
        "info",
        productionMode ? "已切换至生产模式" : "已切换至开发模式",
        productionMode ? PRODUCTION_HINT : "按分组勾选需要执行的烧录步骤",
      );
    },
  );

  watch([phase, () => devices.value.length, () => logs.value.length], publishDebugState, {
    immediate: true,
  });

  onMounted(async () => {
    window.addEventListener("keydown", onKeydown);
    if (isMock) {
      window.addEventListener("dragenter", onDragEnter);
      window.addEventListener("dragover", onDragOver);
      window.addEventListener("dragleave", onDragLeave);
      window.addEventListener("drop", onDrop);
    }
    await Promise.all([loadEngineStatus(), loadDriverInfo()]);
    try {
      unsubscribers.push(await bridge.onEvent(handleEngineEvent));
      unsubscribers.push(
        await bridge.onFileDrop((path) => {
          void openPackageFromPath(path);
        }),
      );
    } catch (error) {
      pushToast("error", "引擎事件监听失败", toErrorMessage(error));
    }
    await runDemo();
  });

  onBeforeUnmount(() => {
    window.removeEventListener("keydown", onKeydown);
    window.removeEventListener("dragenter", onDragEnter);
    window.removeEventListener("dragover", onDragOver);
    window.removeEventListener("dragleave", onDragLeave);
    window.removeEventListener("drop", onDrop);
    for (const unsubscribe of unsubscribers) unsubscribe();
    stopElapsedTimer();
  });

  return {
    // 状态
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
    // 计算
    isMock,
    isRunning,
    appBusy,
    selectedSteps,
    selectedWeightValue,
    selectedBytes,
    // 操作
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
  };
}
