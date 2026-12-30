/**
 * 统一前后端桥接层：
 * - Tauri 真实模式：invoke / listen / plugin-dialog / plugin-opener
 * - 浏览器预览：MockEngine 模拟引擎事件，文件选择用隐藏 <input type=file>
 *
 * 上层 App.vue 只需使用这里的方法与 onEvent(cb)，不感知运行环境。
 */
import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { createMockPreview, createMockPreviewFromFile, MOCK_DRIVER_INFO } from "./mock-data";
import { MockEngine } from "./mock-engine";
import { basename, displayPath, downloadText, sleep } from "./format";
import type {
  CommandItem,
  DeviceEventPayload,
  DriverInfo,
  EngineEvent,
  EngineStatus,
  PackagePreview,
  PartitionItem,
  StartOptions,
} from "./types";

export const isMockMode = !isTauri();

const mockEngine = new MockEngine();
let mockPreview: PackagePreview | null = null;

type Unsubscribe = () => void;

/* ------------------------------------------------------------------ */
/* 归一化（真实模式防御性解析：字段缺失也不崩）                         */
/* ------------------------------------------------------------------ */

function asRecord(value: unknown): Record<string, unknown> {
  return typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};
}

function num(value: unknown): number | null {
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (typeof value === "string" && value.trim() !== "" && Number.isFinite(Number(value))) {
    return Number(value);
  }
  return null;
}

function str(value: unknown, fallback = ""): string {
  return typeof value === "string" ? value : fallback;
}

function normalizeCommand(raw: unknown, index: number): CommandItem {
  const item = asRecord(raw);
  return {
    index,
    command: str(item.command, "unknown"),
    group: str(item.group, "0"),
    image: typeof item.image === "string" ? item.image : null,
    imageSize: num(item.imageSize),
    partition: typeof item.partition === "string" ? item.partition : null,
    name: typeof item.name === "string" ? item.name : null,
    value:
      typeof item.value === "string" || typeof item.value === "number" ? item.value : null,
    productionOnly: item.productionOnly === true,
    weight: num(item.weight),
  };
}

function normalizePartition(raw: unknown, index: number): PartitionItem {
  const item = asRecord(raw);
  return {
    name: str(item.name, `partition-${index}`),
    type: str(item.type, "raw"),
    start: num(item.start) ?? 0,
    size: num(item.size) ?? 0,
    vstart: num(item.vstart) ?? 0,
    vsize: num(item.vsize) ?? 0,
    depth: num(item.depth) ?? 0,
  };
}

function requireValue(commands: CommandItem[], name: string): string {
  const command = commands.find((item) => item.command === "require" && item.name === name);
  return command && command.value !== null ? String(command.value) : "";
}

function normalizePreview(raw: unknown, fallbackPath: string): PackagePreview {
  const item = asRecord(raw);
  const rawCommands = Array.isArray(item.commands) ? item.commands : [];
  const commands = rawCommands.map((command, index) => normalizeCommand(command, index));
  const rawPartitions = Array.isArray(item.partitions) ? item.partitions : [];
  const partitions = rawPartitions.map((partition, index) => normalizePartition(partition, index));
  const path = str(item.path, fallbackPath);
  return {
    path,
    name: str(item.name, basename(path)),
    sizeBytes: num(item.sizeBytes) ?? 0,
    product: str(item.product, requireValue(commands, "product")),
    version: str(item.version, requireValue(commands, "version")),
    bootromVersion: str(item.bootromVersion, requireValue(commands, "version-bootrom")),
    commands,
    partitions,
  };
}

function normalizeEngineStatus(raw: unknown): EngineStatus {
  const item = asRecord(raw);
  return {
    loaded: item.loaded === true,
    enginePath: typeof item.enginePath === "string" ? item.enginePath : null,
    error: typeof item.error === "string" && item.error ? item.error : null,
  };
}

function normalizeDriverInfo(raw: unknown): DriverInfo {
  const item = asRecord(raw);
  const installerPath = typeof item.installerPath === "string" ? item.installerPath : null;
  const platform = str(item.platform, "unknown");
  return {
    available: item.available === true || Boolean(installerPath),
    installerPath,
    driverDir: typeof item.driverDir === "string" ? item.driverDir : null,
    platform,
  };
}

function normalizeDevice(raw: unknown): DeviceEventPayload {
  const item = asRecord(raw);
  return {
    path: str(item.path, "COM?"),
    order: num(item.order) ?? 0,
    status: str(item.status, "UNKNOWN"),
    enabled: item.enabled === true,
    progress: num(item.progress) ?? 0,
    locationInfo: str(item.locationInfo, ""),
  };
}

/** 将后端 kind 结构或引擎原始 event 结构统一成 EngineEvent。 */
function normalizeEngineEvent(raw: unknown): EngineEvent {
  const payload = asRecord(raw);
  const kind = typeof payload.kind === "string" ? payload.kind : null;
  if (kind === "log") {
    return { kind: "log", message: str(payload.message), locationInfo: str(payload.locationInfo) };
  }
  if (kind === "download-start") return { kind: "download-start" };
  if (kind === "download-stop") return { kind: "download-stop" };
  if (kind === "trainings") {
    return { kind: "trainings", trainings: Array.isArray(payload.trainings) ? payload.trainings : [] };
  }
  if (kind === "device-new") return { kind: "device-new", device: normalizeDevice(payload.device) };
  if (kind === "device-change") {
    return { kind: "device-change", device: normalizeDevice(payload.device) };
  }
  if (kind === "engine-down") return { kind: "engine-down" };

  // 兜底：若后端直接透传引擎原始 JSON（event 数字），按 docs §2 映射。
  const eventNumber = num(payload.event);
  if (eventNumber === 0) {
    return { kind: "log", message: str(payload.message), locationInfo: str(payload.locationInfo) };
  }
  if (eventNumber === 2) return { kind: "download-start" };
  if (eventNumber === 3) return { kind: "download-stop" };
  if (eventNumber === 4) {
    return { kind: "trainings", trainings: Array.isArray(payload.trainings) ? payload.trainings : [] };
  }
  if (eventNumber === 5) return { kind: "device-new", device: normalizeDevice(payload) };
  if (eventNumber === 6) return { kind: "device-change", device: normalizeDevice(payload) };
  return { kind: "unknown", event: eventNumber ?? -1, data: raw };
}

/* ------------------------------------------------------------------ */
/* 浏览器 mock 辅助                                                    */
/* ------------------------------------------------------------------ */

function pickBrowserZip(): Promise<File | null> {
  return new Promise((resolve) => {
    const input = document.createElement("input");
    input.type = "file";
    input.accept = ".zip,application/zip,application/x-zip-compressed";
    input.style.cssText = "position:fixed;left:-9999px;top:-9999px;opacity:0;";
    document.body.appendChild(input);
    let settled = false;
    const cleanup = (): void => {
      input.remove();
    };
    const finish = (file: File | null): void => {
      if (settled) return;
      settled = true;
      cleanup();
      resolve(file);
    };
    input.addEventListener("change", () => finish(input.files?.[0] ?? null));
    input.oncancel = () => finish(null);
    // 部分浏览器取消文件框时不派发 cancel 事件，用窗口重新聚焦兜底。
    window.addEventListener(
      "focus",
      () => {
        setTimeout(() => finish(null), 900);
      },
      { once: true },
    );
    input.click();
    setTimeout(() => finish(null), 120000);
  });
}

function demoMode(): "ready" | "running" | null {
  if (!isMockMode) return null;
  const mode = new URLSearchParams(window.location.search).get("demo");
  return mode === "ready" || mode === "running" ? mode : null;
}

/** mock 打开包：缓存预览并触发引擎初始化日志。 */
function adoptMockPreview(preview: PackagePreview): PackagePreview {
  mockPreview = preview;
  mockEngine.packageOpened(preview);
  return preview;
}

async function openPackageAt(path: string): Promise<PackagePreview> {
  if (isMockMode) {
    await sleep(420);
    return adoptMockPreview(createMockPreview(basename(path)));
  }
  const raw = await invoke("open_package", { path });
  return normalizePreview(raw, path);
}

/* ------------------------------------------------------------------ */
/* 公共 API                                                            */
/* ------------------------------------------------------------------ */

export const bridge = {
  isMockMode,
  demoMode,

  async engineStatus(): Promise<EngineStatus> {
    if (isMockMode) {
      const status = mockEngine.status();
      return { loaded: status.loaded, enginePath: status.enginePath, error: status.error };
    }
    return normalizeEngineStatus(await invoke("engine_status"));
  },

  async openPackage(options?: { demo?: boolean }): Promise<PackagePreview | null> {
    if (isMockMode) {
      if (options?.demo) {
        await sleep(620);
        return adoptMockPreview(createMockPreview());
      }
      const file = await pickBrowserZip();
      await sleep(520);
      if (file) {
        return adoptMockPreview(createMockPreviewFromFile(file));
      }
      // 演示场景下取消选择时回退到默认假包（便于截图/演示）
      if (demoMode()) {
        return adoptMockPreview(createMockPreview());
      }
      return null;
    }
    const picked = await openDialog({
      multiple: false,
      directory: false,
      title: "选择 ASR Aboot 固件包",
      filters: [{ name: "固件包", extensions: ["zip"] }],
    });
    if (typeof picked !== "string") return null;
    return openPackageAt(picked);
  },

  openPackageAt,

  /** 浏览器 HTML5 拖拽入口（真实模式由 Tauri 原生 drop 事件处理）。 */
  async openDroppedFile(file: File): Promise<PackagePreview> {
    if (!isMockMode) throw new Error("真实模式请使用窗口拖拽事件");
    await sleep(420);
    return adoptMockPreview(createMockPreviewFromFile(file));
  },

  async startDownload(options: StartOptions): Promise<void> {
    if (isMockMode) {
      if (!mockPreview) throw new Error("尚未加载固件包");
      mockEngine.start(options, mockPreview);
      return;
    }
    await invoke("start_download", { options });
  },

  async stopDownload(): Promise<void> {
    if (isMockMode) {
      mockEngine.stop();
      return;
    }
    await invoke("stop_download");
  },

  async enableDevice(path: string): Promise<void> {
    if (isMockMode) {
      mockEngine.enableDevice(path);
      return;
    }
    await invoke("enable_device", { path });
  },

  async getTrainings(): Promise<void> {
    if (isMockMode) {
      mockEngine.getTrainings();
      return;
    }
    await invoke("get_trainings");
  },

  async driverInfo(): Promise<DriverInfo> {
    if (isMockMode) return { ...MOCK_DRIVER_INFO };
    return normalizeDriverInfo(await invoke("driver_info"));
  },

  /** 打开驱动安装器；返回 false 表示浏览器预览模式。 */
  async installDriver(info: DriverInfo): Promise<boolean> {
    if (isMockMode) return false;
    if (!info.available || !info.installerPath) throw new Error("未找到驱动安装程序");
    const { openPath } = await import("@tauri-apps/plugin-opener");
    await openPath(displayPath(info.installerPath));
    return true;
  },

  async revealDriver(info: DriverInfo): Promise<boolean> {
    if (isMockMode) return false;
    const target = info.driverDir ?? info.installerPath;
    if (!target) throw new Error("未找到驱动目录");
    const { revealItemInDir } = await import("@tauri-apps/plugin-opener");
    await revealItemInDir(displayPath(target));
    return true;
  },

  /** 导出日志：真实模式弹保存对话框；浏览器直接下载。取消返回 false。 */
  async saveLog(contents: string, suggestedName = "gb05-forge.log"): Promise<boolean> {
    if (isMockMode) {
      downloadText(suggestedName, contents);
      return true;
    }
    const path = await saveDialog({
      defaultPath: suggestedName,
      filters: [{ name: "日志", extensions: ["log", "txt"] }],
    });
    if (!path) return false;
    await invoke("write_text_file", { path, contents });
    return true;
  },

  /** 保存任意文本（训练顺序 JSON 等）。取消返回 false。 */
  async saveTextFile(
    contents: string,
    suggestedName: string,
    filters: { name: string; extensions: string[] }[] = [{ name: "JSON", extensions: ["json"] }],
  ): Promise<boolean> {
    if (isMockMode) {
      downloadText(suggestedName, contents, "application/json;charset=utf-8");
      return true;
    }
    const path = await saveDialog({ defaultPath: suggestedName, filters });
    if (!path) return false;
    await invoke("write_text_file", { path, contents });
    return true;
  },

  async onEvent(callback: (event: EngineEvent) => void): Promise<Unsubscribe> {
    if (isMockMode) {
      const unsubscribe = mockEngine.onEvent(callback);
      return unsubscribe;
    }
    const unlisten: UnlistenFn = await listen<unknown>("aboot-event", (event) => {
      callback(normalizeEngineEvent(event.payload));
    });
    return unlisten;
  },

  /** 真实模式：Tauri 原生文件拖拽（浏览器 Preview 由 App 处理 HTML5 拖拽）。 */
  async onFileDrop(callback: (path: string) => void): Promise<Unsubscribe> {
    if (isMockMode) return () => {};
    try {
      const { getCurrentWebview } = await import("@tauri-apps/api/webview");
      return await getCurrentWebview().onDragDropEvent((event) => {
        if (event.payload.type === "drop" && event.payload.paths.length > 0) {
          callback(event.payload.paths[0]);
        }
      });
    } catch {
      return () => {};
    }
  },
};

/*
 * 开发构建（vite dev）专用调试句柄：供端到端自检脚本通过 WebView2 CDP
 * 直接调用真实 bridge。`import.meta.env.DEV` 在 `pnpm build` 时为 false，
 * 生产包中不会暴露。
 */
if (import.meta.env.DEV) {
  (window as Window & { __gb05Bridge?: typeof bridge }).__gb05Bridge = bridge;
}
