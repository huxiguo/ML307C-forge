/** 日志等级推导、消息分词与导出格式化。 */
import type { LogEntry, LogLevel } from "./types";

const TIME_PREFIX = /^\s*(\d{2}:\d{2}:\d{2}\.\d{3})\s+/;

/** 若引擎消息自带时间戳，则拆出来复用，避免 UI 中出现两个时间。 */
export function splitTimePrefix(message: string): { time: string | null; rest: string } {
  const match = TIME_PREFIX.exec(message);
  if (!match) return { time: null, rest: message };
  return { time: match[1], rest: message.slice(match[0].length) };
}

/** 按换行拆分（保留内容，去掉行尾空白与空行）。 */
export function splitLogLines(raw: string): string[] {
  return raw
    .split(/\r?\n/)
    .map((line) => line.replace(/\s+$/, ""))
    .filter((line) => line.length > 0);
}

/** 依据消息文本推导日志等级。 */
export function inferLogLevel(message: string): LogLevel {
  const text = message.trim();
  const lower = text.toLowerCase();
  if (
    /\bfailed\b|\bfailure\b|access denied|\berror\b|\bfatal\b|失败|错误/.test(lower) ||
    /ACCESS DENIED/i.test(text)
  ) {
    return "error";
  }
  if (/\bwarn(?:ing)?\b|警告|warning/.test(lower)) return "warn";
  if (
    /successfully|all finished|succeeded|\bokay\b|\bwrit(?:e|ten) .*success|完成/.test(lower) ||
    /^OKAY\b/.test(text)
  ) {
    return "success";
  }
  if (text.startsWith("#=>") || /\bpreboot\b|\bflasher\b/.test(lower)) return "debug";
  return "info";
}

export type LogTokenType = "text" | "device" | "bracket" | "quote" | "arrow";

export interface LogToken {
  type: LogTokenType;
  text: string;
}

const TOKEN_PATTERN = /(<COM\d+>)|(\[[^\]]{0,120}\])|('[^']{0,120}')|(#=>)/g;

/**
 * 把日志消息拆成可着色的 token：
 * - `<COM3>` 设备标签
 * - `[flash]` 方括号标签
 * - `'cp'` 引号参数
 * - `#=>` 调试箭头
 */
export function tokenizeMessage(message: string): LogToken[] {
  const tokens: LogToken[] = [];
  let cursor = 0;
  for (const match of message.matchAll(TOKEN_PATTERN)) {
    const index = match.index ?? 0;
    if (index > cursor) tokens.push({ type: "text", text: message.slice(cursor, index) });
    const [raw] = match;
    if (raw.startsWith("<")) tokens.push({ type: "device", text: raw });
    else if (raw.startsWith("#")) tokens.push({ type: "arrow", text: raw });
    else if (raw.startsWith("[")) tokens.push({ type: "bracket", text: raw });
    else tokens.push({ type: "quote", text: raw });
    cursor = index + raw.length;
  }
  if (cursor < message.length) tokens.push({ type: "text", text: message.slice(cursor) });
  return tokens;
}

export interface HighlightSegment {
  text: string;
  hit: boolean;
}

/** 在纯文本片段中标记搜索命中（大小写不敏感）。 */
export function highlightText(text: string, query: string): HighlightSegment[] {
  const keyword = query.trim();
  if (!keyword) return [{ text, hit: false }];
  const segments: HighlightSegment[] = [];
  const lowerText = text.toLowerCase();
  const lowerKeyword = keyword.toLowerCase();
  let cursor = 0;
  let index = lowerText.indexOf(lowerKeyword);
  while (index !== -1) {
    if (index > cursor) segments.push({ text: text.slice(cursor, index), hit: false });
    segments.push({ text: text.slice(index, index + keyword.length), hit: true });
    cursor = index + keyword.length;
    index = lowerText.indexOf(lowerKeyword, cursor);
  }
  if (cursor < text.length) segments.push({ text: text.slice(cursor), hit: false });
  return segments.length ? segments : [{ text, hit: false }];
}

/** 导出为纯文本日志。 */
export function logsToText(entries: LogEntry[]): string {
  return entries
    .map((entry) => {
      const location = entry.locationInfo ? ` [${entry.locationInfo}]` : "";
      return `${entry.time} [${entry.level.toUpperCase().padEnd(7)}]${location} ${entry.message}`;
    })
    .join("\r\n");
}
