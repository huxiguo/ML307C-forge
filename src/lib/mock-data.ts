/**
 * 浏览器演示数据：完全取自 `.probe/init_event.json`（真实 ABOOT 引擎 DOWNLOAD_INIT
 * 事件：30 条 commands / 27 个 partitions），仅用于 mock 引擎与 UI 开发预览。
 */
import type { CommandItem, DriverInfo, PackagePreview, PartitionItem } from "./types";

export const MOCK_COMMANDS: CommandItem[] = [
  { index: 0, command: "require", group: "0", image: null, imageSize: null, partition: null, name: "product", value: "arom|arom-tiny", productionOnly: false, weight: null },
  { index: 1, command: "require", group: "0", image: null, imageSize: null, partition: null, name: "version", value: "0.5", productionOnly: false, weight: null },
  { index: 2, command: "require", group: "0", image: null, imageSize: null, partition: null, name: "version-bootrom", value: "2019.01.15", productionOnly: false, weight: null },
  { index: 3, command: "progress", group: "0", image: null, imageSize: null, partition: null, name: "weight", value: 21054862, productionOnly: false, weight: null },
  { index: 4, command: "call", group: "0", image: "preboot.img", imageSize: 25776, partition: null, name: null, value: null, productionOnly: false, weight: null },
  { index: 5, command: "call", group: "0", image: "flasher.img", imageSize: 47960, partition: null, name: null, value: null, productionOnly: false, weight: null },
  { index: 6, command: "partition", group: "0", image: "flashinfo.bin", imageSize: 1008, partition: null, name: null, value: null, productionOnly: false, weight: null },
  { index: 7, command: "partition", group: "0", image: "partition.bin", imageSize: 2188, partition: null, name: null, value: null, productionOnly: false, weight: null },
  { index: 8, command: "flash", group: "1", image: "bootloader.ubi", imageSize: 90112, partition: "bootloader", name: null, value: null, productionOnly: false, weight: 237568 },
  { index: 9, command: "flash", group: "2", image: "partition.bin", imageSize: 2188, partition: "ptable", name: null, value: null, productionOnly: false, weight: 6284 },
  { index: 10, command: "flash", group: "2", image: "fwcerts.bin", imageSize: 2036, partition: "fwcerts", name: null, value: null, productionOnly: false, weight: 14324 },
  { index: 11, command: "flash", group: "2", image: "ReliableData.bin", imageSize: 65536, partition: "rd", name: null, value: null, productionOnly: false, weight: 131072 },
  { index: 12, command: "flash", group: "2", image: "apn.bin", imageSize: 17348, partition: "apn", name: null, value: null, productionOnly: false, weight: 50116 },
  { index: 13, command: "flash", group: "2", image: "cp.bin", imageSize: 3231744, partition: "cp", name: null, value: null, productionOnly: false, weight: 6463488 },
  { index: 14, command: "flash", group: "2", image: "dsp.bin", imageSize: 995658, partition: "dsp", name: null, value: null, productionOnly: false, weight: 1995082 },
  { index: 15, command: "flash", group: "2", image: "rf.bin", imageSize: 20480, partition: "rfbin", name: null, value: null, productionOnly: false, weight: 40960 },
  { index: 16, command: "flash", group: "2", image: "oemapp.bin", imageSize: 1048576, partition: "oemapp", name: null, value: null, productionOnly: false, weight: 2097152 },
  { index: 17, command: "flash", group: "2", image: "logo.bin", imageSize: 65536, partition: "logo", name: null, value: null, productionOnly: false, weight: 131072 },
  { index: 18, command: "flash", group: "2", image: "logo_bin.bin", imageSize: 131072, partition: "logo_bin", name: null, value: null, productionOnly: false, weight: 262144 },
  { index: 19, command: "flash", group: "8", image: "usr_fs.bin", imageSize: 1048576, partition: "usr_fs", name: null, value: null, productionOnly: false, weight: 2097152 },
  { index: 20, command: "flash", group: "9", image: "usr_backup_fs.bin", imageSize: 1048576, partition: "usr_backup_fs", name: null, value: null, productionOnly: false, weight: 2097152 },
  { index: 21, command: "flash", group: "2", image: "Resource.irf", imageSize: 544768, partition: "tts_resource", name: null, value: null, productionOnly: false, weight: 1089536 },
  { index: 22, command: "flash", group: "2", image: "updater.bin", imageSize: 4096, partition: "updater", name: null, value: null, productionOnly: false, weight: 135168 },
  { index: 23, command: "erase", group: "6", image: null, imageSize: null, partition: "flash_nv", name: null, value: null, productionOnly: true, weight: 131072 },
  { index: 24, command: "erase", group: "7", image: null, imageSize: null, partition: "usr_space", name: null, value: null, productionOnly: true, weight: 262144 },
  { index: 25, command: "erase", group: "3", image: null, imageSize: null, partition: "fota_param", name: null, value: null, productionOnly: false, weight: 12288 },
  { index: 26, command: "erase", group: "3", image: null, imageSize: null, partition: "fota_pkg", name: null, value: null, productionOnly: false, weight: 2621440 },
  { index: 27, command: "erase", group: "4", image: null, imageSize: null, partition: "nvm", name: null, value: null, productionOnly: true, weight: 1048576 },
  { index: 28, command: "erase", group: "5", image: null, imageSize: null, partition: "factory_a", name: null, value: null, productionOnly: true, weight: 65536 },
  { index: 29, command: "erase", group: "5", image: null, imageSize: null, partition: "factory_b", name: null, value: null, productionOnly: true, weight: 65536 },
];

export const MOCK_PARTITIONS: PartitionItem[] = [
  { name: "all", type: "group", start: 0, size: 16777216, vstart: 4294967295, vsize: 16777216, depth: 0 },
  { name: "external", type: "flash", start: 0, size: 16777216, vstart: 2147483648, vsize: 16777216, depth: 1 },
  { name: "bootloader", type: "ubi", start: 0, size: 147456, vstart: 2147483648, vsize: 147456, depth: 2 },
  { name: "system", type: "part", start: 147456, size: 4431872, vstart: 2147631104, vsize: 4431872, depth: 2 },
  { name: "ptable", type: "raw", start: 147456, size: 4096, vstart: 2147631104, vsize: 2188, depth: 3 },
  { name: "fwcerts", type: "raw", start: 151552, size: 12288, vstart: 2147635200, vsize: 2036, depth: 3 },
  { name: "rd", type: "raw", start: 163840, size: 65536, vstart: 2147647488, vsize: 65536, depth: 3 },
  { name: "apn", type: "raw", start: 229376, size: 32768, vstart: 2147713024, vsize: 17348, depth: 3 },
  { name: "cp", type: "raw", start: 262144, size: 3231744, vstart: 2147745792, vsize: 3231744, depth: 3 },
  { name: "dsp", type: "raw", start: 3493888, size: 999424, vstart: 2150977536, vsize: 995658, depth: 3 },
  { name: "rfbin", type: "raw", start: 4493312, size: 20480, vstart: 2151976960, vsize: 20480, depth: 3 },
  { name: "logo", type: "raw", start: 4513792, size: 65536, vstart: 2151997440, vsize: 65536, depth: 3 },
  { name: "reserved", type: "raw", start: 4579328, size: 4038656, vstart: 2152062976, vsize: 4038656, depth: 2 },
  { name: "usr_fs", type: "raw", start: 8617984, size: 1048576, vstart: 2156101632, vsize: 1048576, depth: 2 },
  { name: "usr_backup_fs", type: "raw", start: 9666560, size: 1048576, vstart: 2157150208, vsize: 1048576, depth: 2 },
  { name: "logo_bin", type: "raw", start: 10715136, size: 131072, vstart: 2158198784, vsize: 131072, depth: 2 },
  { name: "flash_nv", type: "raw", start: 10846208, size: 131072, vstart: 2158329856, vsize: 131072, depth: 2 },
  { name: "usr_space", type: "raw", start: 10977280, size: 262144, vstart: 2158460928, vsize: 262144, depth: 2 },
  { name: "tts_resource", type: "raw", start: 11239424, size: 544768, vstart: 2158723072, vsize: 544768, depth: 2 },
  { name: "fota_param", type: "raw", start: 11784192, size: 12288, vstart: 2159267840, vsize: 12288, depth: 2 },
  { name: "updater", type: "raw", start: 11796480, size: 131072, vstart: 2159280128, vsize: 4096, depth: 2 },
  { name: "fota_pkg", type: "raw", start: 11927552, size: 2621440, vstart: 2159411200, vsize: 2621440, depth: 2 },
  { name: "nvm", type: "raw", start: 14548992, size: 1048576, vstart: 2162032640, vsize: 1048576, depth: 2 },
  { name: "oemapp", type: "raw", start: 15597568, size: 1048576, vstart: 2163081216, vsize: 1048576, depth: 2 },
  { name: "factory", type: "part", start: 16646144, size: 131072, vstart: 2164129792, vsize: 131072, depth: 2 },
  { name: "factory_a", type: "raw", start: 16646144, size: 65536, vstart: 2164129792, vsize: 65536, depth: 3 },
  { name: "factory_b", type: "raw", start: 16711680, size: 65536, vstart: 2164195328, vsize: 65536, depth: 3 },
];

/** 演示包元信息（与 .probe/test_pkg.zip 实际大小一致）。 */
export const MOCK_PACKAGE = {
  name: "arom-tiny_release_0.5.zip",
  path: "C:\\firmware\\arom-tiny_release_0.5.zip",
  sizeBytes: 19683355,
} as const;

/** 从 commands 的 require 键提取元信息。 */
function requireValue(commands: CommandItem[], name: string): string {
  const command = commands.find((item) => item.command === "require" && item.name === name);
  return command && command.value !== null ? String(command.value) : "";
}

export function createMockPreview(name?: string, sizeBytes?: number): PackagePreview {
  const fileName = name ?? MOCK_PACKAGE.name;
  const path = name ? `C:\\firmware\\${name}` : MOCK_PACKAGE.path;
  return {
    path,
    name: fileName,
    sizeBytes: sizeBytes ?? MOCK_PACKAGE.sizeBytes,
    product: requireValue(MOCK_COMMANDS, "product"),
    version: requireValue(MOCK_COMMANDS, "version"),
    bootromVersion: requireValue(MOCK_COMMANDS, "version-bootrom"),
    commands: MOCK_COMMANDS,
    partitions: MOCK_PARTITIONS,
  };
}

/** 依据用户拖入/选择的文件生成预览（保留真实文件名与大小）。 */
export function createMockPreviewFromFile(file: File): PackagePreview {
  return createMockPreview(file.name, file.size);
}

export const MOCK_DRIVER_INFO: DriverInfo = {
  available: true,
  installerPath: "C:\\Program Files\\GB05 Forge\\drivers\\DrvInstaller_x64.exe",
  driverDir: "C:\\Program Files\\GB05 Forge\\drivers",
  platform: "x64",
};

export const MOCK_ENGINE_PATH = "内置 Aboot 协议引擎（原生）";

/** 这些命令会被 mock 引擎用于生成「真实可信」的日志。 */
export function findCommand(commands: CommandItem[], command: string, partition?: string): CommandItem | undefined {
  return commands.find(
    (item) => item.command === command && (partition === undefined || item.partition === partition),
  );
}
