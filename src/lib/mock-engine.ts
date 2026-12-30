/**
 * 浏览器 mock 引擎：按真实 ABOOT 引擎的时间线行为流式发出 `aboot-event`。
 *
 * 事件形状与 Rust 后端完全一致（kind 映射），因此 App.vue 无需区分真实 / 模拟。
 * 演示节奏被压缩到约 20 秒（真实烧录约 35 秒），日志文案来自引擎真实输出。
 */
import { buildFlashPlan } from "./commands";
import { formatBytes } from "./format";
import type { CommandItem, EngineEvent, PackagePreview, StartOptions } from "./types";

type Listener = (event: EngineEvent) => void;

interface MockDevice {
  path: string;
  order: number;
  status: string;
  enabled: boolean;
  progress: number;
  locationInfo: string;
}

const COM_PATH = "COM3";
const LOCATION = "Port_#0003.Hub_#0006";

/** 时间线（毫秒，相对 start 调用）。 */
const DEVICE_NEW_AT = 2000;
const ACTIVATE_AUTO_AT = 2750;
const BOOT_LOG_STEP = 150;
const FLASH_DURATION = 14200;
const FINISH_DELAY = 420;

export class MockEngine {
  private listeners = new Set<Listener>();
  private timers = new Set<ReturnType<typeof setTimeout>>();
  private ticker: ReturnType<typeof setInterval> | null = null;
  private running = false;
  private device: MockDevice | null = null;
  private preview: PackagePreview | null = null;
  private options: StartOptions | null = null;
  private plan: CommandItem[] = [];
  private totalWeight = 0;
  private flashStartedAt = 0;
  private activated = false;

  onEvent(listener: Listener): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /** 打开固件包时的引擎初始化日志（对应 download_init 之后引擎输出）。 */
  packageOpened(preview: PackagePreview): void {
    window.setTimeout(() => {
      const weighted = preview.commands.filter((command) => (command.weight ?? 0) > 0).length;
      this.log("initializing aboot download engine...");
      this.log("engine init: lwIP stack started.");
      this.log(`loading download.json from package '${preview.name}'...`);
      this.log(
        `download.json parsed: ${preview.commands.length} commands, ${preview.partitions.length} partitions, ${weighted} weighted steps.`,
      );
      this.log("engine callback registered, waiting for download start.");
    }, 80);
  }

  /** 开始一次模拟烧录（立即返回，事件异步推送）。 */
  start(options: StartOptions, preview: PackagePreview): void {
    if (this.running) throw new Error("模拟引擎已在运行中");
    this.reset();
    this.preview = preview;
    this.options = options;
    this.plan = buildFlashPlan(preview.commands, options.disabledGroups ?? [], options.productionMode);
    if (this.plan.length === 0) throw new Error("没有可执行的烧录步骤（请检查命令勾选）");
    this.totalWeight = this.plan.reduce((sum, command) => sum + (command.weight ?? 0), 0) || 1;
    this.running = true;
    this.activated = false;

    // 引擎启动日志
    this.schedule(30, () => {
      this.log("starting aboot download engine...");
      this.log("extracting download.json (3 KB)...");
    });
    this.schedule(260, () => this.log("download engine running in upgrade mode!"));
    this.schedule(430, () => this.log("aboot download engine started successfully."));
    this.schedule(520, () => {
      this.log("getting serial devices list...");
      this.emit({ kind: "download-start" });
    });

    // 设备出现
    this.schedule(DEVICE_NEW_AT, () => {
      this.log("new device arrived.");
      this.device = {
        path: COM_PATH,
        order: 1,
        status: "CONNECTING",
        enabled: false,
        progress: 0,
        locationInfo: LOCATION,
      };
      this.emitDevice("device-new");
    });
    this.schedule(DEVICE_NEW_AT + 260, () => {
      if (!this.device) return;
      this.device.status = "ONLINE";
      this.emitDevice("device-change");
      this.log(`device <${COM_PATH}> is online.`, LOCATION);
    });
    this.schedule(DEVICE_NEW_AT + 420, () => {
      if (!this.device || this.device.enabled) return;
      this.log(`enabling device <${COM_PATH}> ...`, LOCATION);
      if (this.options?.usbAutoEnable) {
        this.schedule(ACTIVATE_AUTO_AT - DEVICE_NEW_AT - 420, () => this.activateDevice());
      } else {
        this.log("auto enable is off, waiting for manual enable.", LOCATION);
      }
    });
    this.schedule(ACTIVATE_AUTO_AT, () => this.activateDevice());

  }

  /** 停止：取消所有定时器、设备离线。 */
  stop(): void {
    if (!this.running && !this.device) return;
    this.running = false;
    this.clearTimers();
    this.log("stopping aboot download engine...");
    if (this.device) {
      this.device.status = "OFFLINE";
      this.device.enabled = false;
      this.emitDevice("device-change");
      this.log(`device <${COM_PATH}> is offline.`, LOCATION);
    }
    this.log("aboot download engine stopped.");
    this.emit({ kind: "download-stop" });
    this.device = null;
  }

  /** 手动启用设备（auto enable 关闭时由 UI 触发）。 */
  enableDevice(path: string): void {
    if (!this.running || !this.device) return;
    if (path !== COM_PATH || this.activated) return;
    this.log(`enabling device <${COM_PATH}> ...`, LOCATION);
    this.schedule(320, () => this.activateDevice());
  }

  /** 查询训练顺序（真实引擎通过 trainings 事件返回）。 */
  getTrainings(): void {
    this.schedule(220, () => {
      this.log("querying training order...");
      this.emit({
        kind: "trainings",
        trainings: [{ order: 1, path: COM_PATH, locationInfo: LOCATION }],
      });
    });
  }

  private activateDevice(): void {
    if (!this.running || !this.device || this.activated) return;
    this.activated = true;
    this.device.enabled = true;
    this.device.status = "RUNNING";
    this.emitDevice("device-change");
    this.log("device enabled successfully.", LOCATION);
    this.log("connected to serial device.", LOCATION);
    this.log("starting to fire device.", LOCATION);
    this.log("device fired successfully.", LOCATION);
    this.schedule(220, () => this.beginFlashing());
  }

  /** 设备激活后：preboot / flasher 引导日志 + 按权重排期写入步骤。 */
  private beginFlashing(): void {
    if (!this.running || !this.preview) return;
    const bootLogs = this.bootLogs(this.preview);
    const bootStart = 80;
    bootLogs.forEach((line, index) => {
      this.schedule(bootStart + index * BOOT_LOG_STEP, () => this.log(line));
    });
    const flashStart = bootStart + bootLogs.length * BOOT_LOG_STEP + 140;

    this.schedule(flashStart - 240, () => {
      this.log("#=> flasher: ready for images, entering write phase");
      this.flashStartedAt = Date.now() + 240;
      this.startProgressTicker();
    });

    // 按权重分配各步骤时长，并在步骤边界生成日志
    let delay = flashStart;
    let elapsedWeight = 0;
    for (let index = 0; index < this.plan.length; index += 1) {
      const command = this.plan[index];
      const weight = command.weight ?? 0;
      const duration = Math.max(40, (weight / this.totalWeight) * FLASH_DURATION);
      const stepStart = delay;
      const ratio = elapsedWeight / this.totalWeight;
      this.schedule(stepStart, () => this.stepStartLogs(command, ratio));
      this.schedule(stepStart + duration * 0.5, () => this.stepWriteLogs(command));
      this.schedule(stepStart + duration * 0.9, () => this.stepDoneLogs(command, index));
      delay += duration;
      elapsedWeight += weight;
    }

    this.schedule(delay + FINISH_DELAY, () => this.finish());
  }

  private bootLogs(preview: PackagePreview): string[] {
    const preboot = preview.commands.find((item) => item.image === "preboot.img");
    const flasher = preview.commands.find((item) => item.image === "flasher.img");
    const partitionCount = preview.partitions.filter((item) => item.depth >= 2).length;
    return [
      "processing command [get bootrom info]",
      "#=> preboot: chip handshake 0x00000001",
      "target reported max download size of 64768 bytes",
      `extracting preboot.img (${Math.max(1, Math.round((preboot?.imageSize ?? 25776) / 1024))} KB)...`,
      "#=> preboot: entering download mode",
      "OKAY [  0.147s]",
      "processing command [call flasher.img]",
      "#=> flasher: uart link established at 115200 baud",
      `extracting flasher.img (${Math.max(1, Math.round((flasher?.imageSize ?? 47960) / 1024))} KB)...`,
      `sending partition table (${partitionCount} partitions)...`,
      "partition table accepted.",
      "OKAY [  0.052s]",
    ];
  }

  private stepStartLogs(command: CommandItem, _ratio: number): void {
    const target = command.partition ?? command.image ?? "unknown";
    if (command.command === "erase") {
      this.log(`Erasing '${target}'...`);
      return;
    }
    if (command.command === "flash") {
      const chunks = this.chunkCount(command);
      this.log(`Erasing '${target}'...`);
      for (let chunk = 1; chunk <= chunks; chunk += 1) {
        const size = Math.max(1, Math.round((command.imageSize ?? 0) / 1024 / chunks));
        const sparse = chunks > 1 ? "sparse " : "";
        this.log(`Sending ${sparse}'${target}' ${chunk}/${chunks} (${size} KB)...`);
      }
    }
  }

  private stepWriteLogs(command: CommandItem): void {
    if (command.command !== "flash") return;
    const target = command.partition ?? command.image ?? "unknown";
    const chunks = this.chunkCount(command);
    for (let chunk = 1; chunk <= chunks; chunk += 1) {
      this.log(`Writing '${target}' ${chunk}/${chunks}...`);
    }
  }

  private stepDoneLogs(command: CommandItem, index: number): void {
    const target = command.partition ?? command.image ?? "unknown";
    const seconds = (0.06 + (index % 9) * 0.021).toFixed(3);
    this.log(`OKAY [  ${seconds}s]`);
    if (command.command === "erase") {
      this.log(`partition '${target}' erased successfully.`);
    } else {
      this.log(`partition '${target}' written successfully.`);
    }
    if ((command.imageSize ?? 0) > 1024 * 1024) {
      this.log(`#=> crc32 verified for '${target}' (${formatBytes(command.imageSize)}).`);
    }
  }

  private chunkCount(command: CommandItem): number {
    const size = command.imageSize ?? 0;
    if (size > 2 * 1024 * 1024) return 3;
    if (size > 512 * 1024) return 2;
    return 1;
  }

  private startProgressTicker(): void {
    if (this.ticker) clearInterval(this.ticker);
    this.ticker = setInterval(() => {
      if (!this.running || !this.device) return;
      const elapsed = Date.now() - this.flashStartedAt;
      const fraction = Math.min(1, Math.max(0, elapsed / FLASH_DURATION));
      const weight = Math.floor(this.totalWeight * fraction);
      if (weight > this.device.progress) {
        this.device.progress = weight;
        this.emitDevice("device-change");
      }
    }, 160);
  }

  private finish(): void {
    if (!this.running || !this.device) return;
    this.running = false;
    this.clearTimers();
    this.device.progress = this.totalWeight;
    this.device.status = "SUCCEEDED";
    this.emitDevice("device-change");
    this.log("all partitions verified.");
    this.log("all finished. total time: 34.904s");
    this.log(`device <${COM_PATH}> extinguished successfully.`, LOCATION);
    this.log(`device <${COM_PATH}> is now offline.`, LOCATION);
    this.emit({ kind: "download-stop" });
  }

  private log(message: string, locationInfo = ""): void {
    this.emit({ kind: "log", message, locationInfo });
  }

  private emitDevice(kind: "device-new" | "device-change"): void {
    if (!this.device) return;
    this.emit({ kind, device: { ...this.device } });
  }

  private emit(event: EngineEvent): void {
    for (const listener of this.listeners) {
      try {
        listener(event);
      } catch (error) {
        console.error("[mock-engine] listener failed", error);
      }
    }
  }

  private schedule(delay: number, action: () => void): void {
    const timer = setTimeout(() => {
      this.timers.delete(timer);
      if (!this.running) return;
      try {
        action();
      } catch (error) {
        console.error("[mock-engine] scheduled action failed", error);
      }
    }, Math.max(0, delay));
    this.timers.add(timer);
  }

  private clearTimers(): void {
    for (const timer of this.timers) clearTimeout(timer);
    this.timers.clear();
    if (this.ticker) {
      clearInterval(this.ticker);
      this.ticker = null;
    }
  }

  private reset(): void {
    this.clearTimers();
    this.device = null;
    this.running = false;
    this.activated = false;
    this.totalWeight = 0;
  }

  /** 引擎状态（mock 永远就绪）。 */
  status(): { loaded: boolean; enginePath: string; error: null } {
    return { loaded: true, enginePath: "内置 Aboot 协议引擎（原生）", error: null };
  }
}
