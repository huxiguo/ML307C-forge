import type { DeviceIdConfig, DeviceIdUiSegment } from "./types";

export const DEVICE_ID_PREFIX_LENGTH = 6;
export const DEVICE_ID_SERIAL_MAX = 999_999;

/** 把界面字符串配置转换为后端契约；错误直接返回给用户，不静默修正。 */
export function buildDeviceIdConfig(
  prefix: string,
  rows: DeviceIdUiSegment[],
): { config?: DeviceIdConfig; error?: string } {
  if (!/^\d{6}$/.test(prefix)) {
    return { error: "设备编号前缀必须是 6 位纯数字（2 位年份 + 4 位批次）" };
  }
  if (rows.length === 0) return { error: "至少需要配置一个串口编号段" };

  const seen = new Set<string>();
  const segments: DeviceIdConfig["segments"] = [];
  for (const [index, row] of rows.entries()) {
    const rowNumber = index + 1;
    const port = row.port.trim().toUpperCase();
    if (!port) return { error: `第 ${rowNumber} 个编号段没有填写串口` };
    if (!/^[\x00-\x7f]+$/.test(port)) {
      return { error: `第 ${rowNumber} 个编号段的串口名必须是 ASCII 字符` };
    }
    if (seen.has(port)) return { error: `串口 ${port} 配置了多个编号段` };
    seen.add(port);
    if (!/^\d{1,6}$/.test(row.start) || !/^\d{1,6}$/.test(row.end)) {
      return { error: `串口 ${port} 的起止号码必须是最多 6 位纯数字` };
    }
    const start = Number(row.start);
    const end = Number(row.end);
    if (start > DEVICE_ID_SERIAL_MAX || end > DEVICE_ID_SERIAL_MAX) {
      return { error: `串口 ${port} 的号段必须在 000000～999999 内` };
    }
    if (start > end) return { error: `串口 ${port} 的起始号码大于结束号码` };
    const overlap = segments.find((item) => start <= item.end && item.start <= end);
    if (overlap) {
      return { error: `串口 ${port} 与串口 ${overlap.port} 的编号段重叠，请调整号段` };
    }
    segments.push({ port, start, end });
  }
  return { config: { prefix, segments } };
}

export function formatSerial(value: number): string {
  return String(value).padStart(6, "0");
}
