/**
 * 内联线性图标集（stroke 1.7，24×24 视图框）。
 * 仅维护 SVG 内部标记，由 AppIcon.vue 统一包装；不使用 emoji / 外链图标库。
 */
export interface IconDef {
  /** SVG inner markup（静态常量，不含用户数据）。 */
  body: string;
  /** 部分图标为实心（播放/停止），需要 fill。 */
  filled?: boolean;
}

export const ICONS: Record<string, IconDef> = {
  chip: {
    body: '<rect x="7" y="7" width="10" height="10" rx="2.2"/><path d="M9.4 3.4v3.2M14.6 3.4v3.2M9.4 17.4v3.2M14.6 17.4v3.2M3.4 9.4h3.2M3.4 14.6h3.2M17.4 9.4h3.2M17.4 14.6h3.2"/>',
  },
  zap: {
    body: '<path d="M13 2.5 4.8 13.2h5.9L11 21.5l8.2-10.7h-5.9z"/>',
  },
  flame: {
    body: '<path d="M12 3.2c1 3.4 4 5 4 8.6a4 4 0 0 1-8 0c0-1.4.5-2.6 1.4-3.6.2 1.6 1.1 2.6 2.1 3 .1-2.7-.8-4.9.5-8z"/><path d="M12 21.2a6.2 6.2 0 0 0 6.2-6.2"/>',
  },
  folder: {
    body: '<path d="M3.5 7.6A2.6 2.6 0 0 1 6.1 5h3.1l2.1 2.2h6.6a2.6 2.6 0 0 1 2.6 2.6v6.6a2.6 2.6 0 0 1-2.6 2.6H6.1a2.6 2.6 0 0 1-2.6-2.6z"/>',
  },
  usb: {
    body: '<circle cx="10.2" cy="6.8" r="1.1"/><circle cx="4.6" cy="19.4" r="1.1"/><path d="M5.1 18.9 18.8 5.2"/><path d="m21 3-3.2 1 2.2 2.2z"/><path d="M9.2 7.6 5.6 11l1.6 4"/><path d="m10.4 13.6 4.6 1.8 3.2-3.2"/><path d="m17.2 11.8 1-1 1 1-1 1z"/>',
  },
  plug: {
    body: '<path d="M12 3.2v7.6"/><path d="M7.4 10.8h9.2v2.1a4.6 4.6 0 0 1-9.2 0z"/><path d="M12 17.5v3.3"/>',
  },
  refresh: {
    body: '<path d="M20.4 12a8.4 8.4 0 1 1-2.4-5.9"/><path d="M20.4 3.6V9h-5.4"/>',
  },
  check: {
    body: '<path d="m5 12.6 4.5 4.4L19 7.2"/>',
  },
  x: {
    body: '<path d="M6 6l12 12M18 6 6 18"/>',
  },
  "chevron-down": {
    body: '<path d="m6 9.5 6 6 6-6"/>',
  },
  "chevron-right": {
    body: '<path d="m9.5 6 6 6-6 6"/>',
  },
  list: {
    body: '<path d="M8.5 6h12M8.5 12h12M8.5 18h12"/><path d="M3.8 6h.01M3.8 12h.01M3.8 18h.01"/>',
  },
  layers: {
    body: '<path d="m12 3 9 5-9 5-9-5z"/><path d="m3.6 12.4 8.4 4.7 8.4-4.7"/><path d="m3.6 16.9 8.4 4.7 8.4-4.7"/>',
  },
  search: {
    body: '<circle cx="11" cy="11" r="6.4"/><path d="m20 20-4.3-4.3"/>',
  },
  copy: {
    body: '<rect x="8.6" y="8.6" width="10.9" height="10.9" rx="2.2"/><path d="M15.4 5.6H7A2.4 2.4 0 0 0 4.6 8v8.4"/>',
  },
  download: {
    body: '<path d="M12 3.6V15"/><path d="m7.6 10.8 4.4 4.4 4.4-4.4"/><path d="M4.6 20.4h14.8"/>',
  },
  trash: {
    body: '<path d="M4.6 7h14.8"/><path d="M9.6 7V4.6h4.8V7"/><path d="m6.6 7 .8 12.2a1.5 1.5 0 0 0 1.5 1.4h6.2a1.5 1.5 0 0 0 1.5-1.4L17.4 7"/><path d="M10.2 11v6M13.8 11v6"/>',
  },
  expand: {
    body: '<path d="M4 9V5.6A1.6 1.6 0 0 1 5.6 4H9"/><path d="M15 4h3.4A1.6 1.6 0 0 1 20 5.6V9"/><path d="M20 15v3.4a1.6 1.6 0 0 1-1.6 1.6H15"/><path d="M9 20H5.6A1.6 1.6 0 0 1 4 18.4V15"/>',
  },
  collapse: {
    body: '<path d="M9 4v3.4A1.6 1.6 0 0 1 7.4 9H4"/><path d="M15 4v3.4A1.6 1.6 0 0 0 16.6 9H20"/><path d="M20 15h-3.4A1.6 1.6 0 0 0 15 16.6V20"/><path d="M4 15h3.4A1.6 1.6 0 0 1 9 16.6V20"/>',
  },
  "arrow-down": {
    body: '<path d="M12 4.4v15.2"/><path d="m5.6 13 6.4 6.4L18.4 13"/>',
  },
  "arrow-right": {
    body: '<path d="M4.4 12h15.2"/><path d="m13 5.6 6.4 6.4-6.4 6.4"/>',
  },
  info: {
    body: '<circle cx="12" cy="12" r="8.4"/><path d="M12 11v5.6"/><path d="M12 7.7h.01"/>',
  },
  "alert-triangle": {
    body: '<path d="M10.3 4.2 2.7 17.4a1.9 1.9 0 0 0 1.7 2.9h15.2a1.9 1.9 0 0 0 1.7-2.9L13.7 4.2a2 2 0 0 0-3.4 0z"/><path d="M12 9.4v4.1"/><path d="M12 16.8h.01"/>',
  },
  "alert-circle": {
    body: '<circle cx="12" cy="12" r="8.4"/><path d="M12 7.5V13"/><path d="M12 16.5h.01"/>',
  },
  sparkles: {
    body: '<path d="M11.6 3.4c.5 3.5 1.9 4.9 5.4 5.4-3.5.5-4.9 1.9-5.4 5.4-.5-3.5-1.9-4.9-5.4-5.4 3.5-.5 4.9-1.9 5.4-5.4z"/><path d="M18.4 15.4c.2 1.5.9 2.2 2.4 2.4-1.5.2-2.2.9-2.4 2.4-.2-1.5-.9-2.2-2.4-2.4 1.5-.2 2.2-.9 2.4-2.4z"/>',
  },
  clock: {
    body: '<circle cx="12" cy="12" r="8.4"/><path d="M12 7.2v5.2l3.4 2"/>',
  },
  sliders: {
    body: '<path d="M4 8h6.4M17 8h3"/><circle cx="14" cy="8" r="2.2"/><path d="M4 16h3M13.6 16H20"/><circle cx="10.4" cy="16" r="2.2"/>',
  },
  external: {
    body: '<path d="M14 4.5h5.5V10"/><path d="m19.5 4.5-8.5 8.5"/><path d="M18.5 14v4.4a1.6 1.6 0 0 1-1.6 1.6H5.6A1.6 1.6 0 0 1 4 18.4V7.1a1.6 1.6 0 0 1 1.6-1.6H10"/>',
  },
  shield: {
    body: '<path d="M12 3.4 19.5 6v5.4c0 4.7-3.2 8.1-7.5 9.4-4.3-1.3-7.5-4.7-7.5-9.4V6z"/><path d="m9.1 12 2 2 3.8-3.8"/>',
  },
  terminal: {
    body: '<rect x="3.6" y="4.6" width="16.8" height="14.8" rx="2.3"/><path d="m7.2 9.6 2.9 2.4-2.9 2.4"/><path d="M13 14.8h4"/>',
  },
  activity: {
    body: '<path d="M3 12h3.9l2.2-6.2 4.2 12.4 2-6.2H21"/>',
  },
  target: {
    body: '<circle cx="12" cy="12" r="8.4"/><circle cx="12" cy="12" r="4.4"/><path d="M12 3.6v2M12 18.4v2M3.6 12h2M18.4 12h2"/>',
  },
  power: {
    body: '<path d="M12 3.5v8"/><path d="M6.8 6.6a8 8 0 1 0 10.4 0"/>',
  },
  stop: {
    body: '<rect x="6.2" y="6.2" width="11.6" height="11.6" rx="2.2"/>',
    filled: true,
  },
  play: {
    body: '<path d="M8.2 5.3v13.4L19.4 12z"/>',
    filled: true,
  },
  drive: {
    body: '<rect x="3.6" y="4.8" width="16.8" height="10.4" rx="2.2"/><path d="M3.6 11.2h16.8"/><path d="M6.8 15.2v4h10.4v-4"/>',
  },
  database: {
    body: '<ellipse cx="12" cy="6" rx="7.8" ry="2.9"/><path d="M4.2 6v12c0 1.6 3.5 2.9 7.8 2.9s7.8-1.3 7.8-2.9V6"/><path d="M4.2 12c0 1.6 3.5 2.9 7.8 2.9s7.8-1.3 7.8-2.9"/>',
  },
  file: {
    body: '<path d="M6.2 3.6h6.9l4.7 4.7v12.1H6.2z"/><path d="M13.1 3.6v4.7h4.7"/>',
  },
  lock: {
    body: '<rect x="5" y="10.4" width="14" height="10.2" rx="2.2"/><path d="M8.5 10.4V7.5a3.5 3.5 0 0 1 7 0v2.9"/>',
  },
  save: {
    body: '<path d="M5 3.8h11l3.2 3.2v13.2H5z"/><path d="M8.6 3.8v6.1h6.8V3.8"/><path d="M8.6 20.2v-6.4h6.8v6.4"/>',
  },
  gauge: {
    body: '<path d="M4 17.2a8 8 0 1 1 16 0"/><path d="m12.6 13.4 4-4"/><circle cx="12" cy="13.7" r="1.1"/>',
  },
  wrench: {
    body: '<path d="M14.8 6.4a3.9 3.9 0 0 0 5 5L11 20.2 3.8 13 12.5 4.3z"/>',
  },
  "arrow-up": {
    body: '<path d="M12 19.6V4.4"/><path d="m5.6 11 6.4-6.4L18.4 11"/>',
  },
  dot: {
    body: '<circle cx="12" cy="12" r="3.2"/>',
    filled: true,
  },
};
