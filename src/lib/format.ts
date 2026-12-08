/** 纯函数格式化工具（无 Vue 依赖，便于复用与测试）。 */

/** 字节 → 人类可读（1024 进制）。 */
export function formatBytes(bytes: number | null | undefined, digits = 1): string {
  if (bytes === null || bytes === undefined || Number.isNaN(bytes)) return "—";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = -1;
  do {
    value /= 1024;
    unit += 1;
  } while (value >= 1024 && unit < units.length - 1);
  const fixed = value >= 100 ? value.toFixed(0) : value.toFixed(digits);
  return `${trimZero(fixed)} ${units[unit]}`;
}

/** 权重 → 紧凑写法（19.48M / 237.6K）。 */
export function formatWeight(weight: number | null | undefined): string {
  if (weight === null || weight === undefined || Number.isNaN(weight)) return "—";
  if (weight >= 1048576) return `${trimZero((weight / 1048576).toFixed(2))}M`;
  if (weight >= 1024) return `${trimZero((weight / 1024).toFixed(1))}K`;
  return String(weight);
}

/** 百分比，clamp 到 0–100。 */
export function clampPercent(value: number): number {
  if (!Number.isFinite(value)) return 0;
  return Math.min(100, Math.max(0, value));
}

export function formatPercent(value: number, digits = 0): string {
  const p = clampPercent(value);
  return `${p.toFixed(digits)}%`;
}

/** Hex 地址（默认 8 位，如 0x04000000）。 */
export function formatHex(value: number | null | undefined, width = 8): string {
  if (value === null || value === undefined || Number.isNaN(value)) return "—";
  return `0x${value.toString(16).toUpperCase().padStart(width, "0")}`;
}

/** 毫秒 → mm:ss.d（超过 1 小时显示 h:mm:ss）。 */
export function formatDuration(ms: number): string {
  const safe = Math.max(0, ms);
  const totalSec = safe / 1000;
  const hours = Math.floor(totalSec / 3600);
  const minutes = Math.floor((totalSec % 3600) / 60);
  const seconds = Math.floor(totalSec % 60);
  const tenth = Math.floor((safe % 1000) / 100);
  const mm = String(minutes).padStart(2, "0");
  const ss = String(seconds).padStart(2, "0");
  if (hours > 0) return `${hours}:${mm}:${ss}`;
  return `${mm}:${ss}.${tenth}`;
}

export function formatClock(date = new Date()): string {
  const hh = String(date.getHours()).padStart(2, "0");
  const mm = String(date.getMinutes()).padStart(2, "0");
  const ss = String(date.getSeconds()).padStart(2, "0");
  const ms = String(date.getMilliseconds()).padStart(3, "0");
  return `${hh}:${mm}:${ss}.${ms}`;
}

/** 千分位整数。 */
export function formatInt(value: number | null | undefined): string {
  if (value === null || value === undefined || Number.isNaN(value)) return "—";
  return value.toLocaleString("en-US");
}

/** 从 Windows / POSIX 路径中取文件名。 */
export function basename(path: string | null | undefined): string {
  if (!path) return "";
  const normalized = path.replace(/\\/g, "/");
  const parts = normalized.split("/");
  return parts[parts.length - 1] || path;
}

/** 中段截断（保留头尾，适合路径展示）。 */
export function ellipsisMiddle(text: string, max = 60): string {
  if (text.length <= max) return text;
  const head = Math.ceil((max - 1) / 2);
  const tail = Math.floor((max - 1) / 2);
  return `${text.slice(0, head)}…${text.slice(text.length - tail)}`;
}

/** 去掉 Windows verbatim 前缀（`\\?\`），用于状态栏/弹层可读展示。 */
export function displayPath(path: string | null | undefined): string {
  if (!path) return "";
  return path.replace(/^\\\\\?\\/, "").replace(/^\\\?\?\\/, "");
}

/** 去掉小数末尾多余的 0（保留 "0"）。 */
function trimZero(text: string): string {
  return text.includes(".") ? text.replace(/\.?0+$/, "") : text;
}

export function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** 复制文本：优先 Clipboard API，失败回退 execCommand。 */
export async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    /* fall through to legacy path */
  }
  try {
    const area = document.createElement("textarea");
    area.value = text;
    area.setAttribute("readonly", "");
    area.style.position = "fixed";
    area.style.opacity = "0";
    area.style.pointerEvents = "none";
    document.body.appendChild(area);
    area.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(area);
    return ok;
  } catch {
    return false;
  }
}

/** 把任意抛出物转成可展示的错误文案（后端 reject 的是中文字符串）。 */
export function toErrorMessage(error: unknown): string {
  if (typeof error === "string") return error;
  if (error instanceof Error) return error.message || "未知错误";
  if (error && typeof error === "object" && "message" in error) {
    const message = (error as { message?: unknown }).message;
    if (typeof message === "string") return message;
  }
  return "未知错误";
}

/** 浏览器环境触发文件下载。 */
export function downloadText(filename: string, contents: string, mime = "text/plain;charset=utf-8"): void {
  const blob = new Blob([contents], { type: mime });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename;
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  setTimeout(() => URL.revokeObjectURL(url), 4000);
}
