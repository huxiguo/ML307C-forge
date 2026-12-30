/**
 * GB05 Forge —— 前后端契约类型。
 *
 * 数据来源：
 * - `docs/engine-integration.md` §2 DOWNLOAD_INIT 负载（commands / partitions 原样透传）
 * - `src-tauri` 命令返回结构与 `aboot-event` 的 `kind` 事件映射
 * - `.probe/init_event.json`（真实 ABOOT 引擎事件样本）
 *
 * 字段一律 camelCase；Rust 端通过 serde(rename_all = "camelCase") 对齐。
 */

/** 日志等级：由消息文本推导，用于过滤与着色。 */
export type LogLevel = "info" | "success" | "warn" | "error" | "debug";

/** DOWNLOAD_INIT.commands 的单项（缺失字段归一到 null / false）。 */
export interface CommandItem {
  /** 在 commands 数组中的原始下标，用于稳定 key 与排序。 */
  index: number;
  /** require / progress / call / partition / flash / erase */
  command: string;
  /** "0" 表示强制组，不可取消。 */
  group: string;
  image: string | null;
  imageSize: number | null;
  partition: string | null;
  /** require 类命令的键（product / version / version-bootrom / weight）。 */
  name: string | null;
  value: string | number | null;
  /** 仅生产模式执行（开发模式下锁定未选）。 */
  productionOnly: boolean;
  /** 进度权重（字节语义的累计权重）。 */
  weight: number | null;
}

/** DOWNLOAD_INIT.partitions 的单项。 */
export interface PartitionItem {
  name: string;
  type: string;
  start: number;
  size: number;
  vstart: number;
  vsize: number;
  depth: number;
}

/** 固件包预览：由 open_package 返回。 */
export interface PackagePreview {
  path: string;
  name: string;
  sizeBytes: number;
  product: string;
  version: string;
  bootromVersion: string;
  commands: CommandItem[];
  partitions: PartitionItem[];
}

/** 设备状态：引擎可能返回 FAILED... 前缀的任意失败态。 */
export type DeviceStatus =
  | "CONNECTING"
  | "ONLINE"
  | "RUNNING"
  | "SUCCEEDED"
  | "OFFLINE"
  | "FAILED"
  | (string & {});

/** UI 设备模型：以 locationInfo 作为稳定 id 合并 new / change 事件。 */
export interface Device {
  id: string;
  path: string;
  order: number;
  status: DeviceStatus;
  enabled: boolean;
  /** 累计进度权重（不是百分比）。 */
  progress: number;
}

/** 传给后端的一个串口号段（闭区间，数字形式）。 */
export interface DeviceIdSegment {
  port: string;
  start: number;
  end: number;
}

/** 生产设备编号配置：YYBBBB + 每口独立的 SSSSSS 号段。 */
export interface DeviceIdConfig {
  prefix: string;
  segments: DeviceIdSegment[];
}

/** 界面输入保留前导零，开始烧录时再转换并校验。 */
export interface DeviceIdUiSegment {
  port: string;
  start: string;
  end: string;
}

/** aboot_download_start 的参数（生产模式不传 disabledGroups）。 */
export interface StartOptions {
  baudRate: number;
  usbOnly: boolean;
  usbAutoEnable: boolean;
  enableOnce: boolean;
  productionMode: boolean;
  atFallback: boolean;
  reboot: boolean;
  autoBoot: boolean;
  dumpEnable: boolean;
  disabledGroups?: string[];
  deviceId?: DeviceIdConfig;
}

/** 应用状态机。 */
export type Phase =
  | "idle"
  | "loading-package"
  | "ready"
  | "starting"
  | "waiting-device"
  | "flashing"
  | "success"
  | "stopped"
  | "error";

/** 设备事件负载（kind: device-new / device-change）。 */
export interface DeviceEventPayload {
  path: string;
  order: number;
  status: DeviceStatus;
  enabled: boolean;
  progress: number;
  locationInfo: string;
}

/**
 * `aboot-event` 事件。后端把引擎原始 JSON 映射为带 `kind` 的结构；
 * mock 引擎发出完全相同的形状，前端只按 kind 分发。
 */
export type EngineEvent =
  | { kind: "log"; message: string; locationInfo: string }
  | { kind: "download-start" }
  | { kind: "download-stop" }
  | { kind: "trainings"; trainings: unknown[] }
  | { kind: "device-new"; device: DeviceEventPayload }
  | { kind: "device-change"; device: DeviceEventPayload }
  | { kind: "engine-down" }
  | { kind: "unknown"; event: number; data: unknown };

/** 引擎状态：engine_status。 */
export interface EngineStatus {
  loaded: boolean;
  /** 内置原生引擎的显示名称（旧版本为 aboot.dll 路径）。 */
  enginePath: string | null;
  error: string | null;
}

/** 驱动信息：driver_info。 */
export interface DriverInfo {
  available: boolean;
  installerPath: string | null;
  driverDir: string | null;
  platform: "x64" | "x86" | "unknown" | (string & {});
}

/** 日志控制台条目。 */
export interface LogEntry {
  id: number;
  /** HH:mm:ss.SSS */
  time: string;
  level: LogLevel;
  message: string;
  /** 引擎事件里的 USB 物理位置；空串表示无。 */
  locationInfo: string;
}

/** 前端设置（部分只影响 UI，开始烧录时映射为 StartOptions）。 */
export interface UiOptions {
  productionMode: boolean;
  usbOnly: boolean;
  usbAutoEnable: boolean;
  atFallback: boolean;
  completion: "none" | "reboot" | "boot";
  baudRate: number;
  displayLog: boolean;
  saveLog: boolean;
  enableOnce: boolean;
  dumpEnable: boolean;
  deviceIdPrefix: string;
  deviceIdSegments: DeviceIdUiSegment[];
}

export type ToastKind = "success" | "error" | "info";

export interface ToastItem {
  id: number;
  kind: ToastKind;
  title: string;
  detail?: string;
}

/** 供截图/调试脚本读取的只读快照（仅浏览器 mock 模式挂载）。 */
export interface DemoDebugState {
  phase: Phase;
  devices: number;
  logs: number;
}
