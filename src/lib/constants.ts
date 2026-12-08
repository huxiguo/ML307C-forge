/** 全局常量与静态配置。 */

export const APP_VERSION = "1.0.0";

/** 应用显示名与版本（TopBar / 状态栏）。 */
export const APP_NAME = "GB05 FORGE";
export const APP_TAGLINE = "ABOOT 烧录工作台";

/** 可选波特率；USB 模式下引擎忽略该值。 */
export const BAUD_RATES = [115200, 230400, 460800, 921600] as const;
export type BaudRate = (typeof BAUD_RATES)[number];

/** 日志最多保留行数（spec: 5000）。 */
export const MAX_LOG_LINES = 5000;

/** 日志控制台单次最多渲染行数（性能保护，内存仍保留 5000）。 */
export const MAX_RENDERED_LOGS = 1400;

/** 各阶段对应的步骤索引（0..4）。 */
export const STEPS = [
  { title: "选择固件包", hint: "解析下载清单" },
  { title: "引擎就绪", hint: "aboot.dll 已装载" },
  { title: "等待设备", hint: "监听 USB 下载口" },
  { title: "写入镜像", hint: "擦除 / 写入 / 校验" },
  { title: "烧录完成", hint: "设备启动" },
] as const;

/** 生产模式提示。 */
export const PRODUCTION_HINT = "生产模式将执行全部命令（含生产专用擦除），引擎侧会关闭日志输出。";
