/** 烧录清单（commands）分组、选择与权重计算。 */
import type { CommandItem } from "./types";

export interface CommandGroupView {
  /** group id，例如 "0" / "2" */
  id: string;
  commands: CommandItem[];
  weight: number;
  imageCount: number;
  /** 该组所有命令均为 productionOnly */
  productionOnly: boolean;
  /** 是否含可执行权重步骤（用于展示） */
  executable: boolean;
}

/** 命令类型 → 展示标签。 */
export const COMMAND_LABELS: Record<string, string> = {
  require: "REQUIRE",
  progress: "PROGRESS",
  call: "CALL",
  partition: "PARTITION",
  flash: "FLASH",
  erase: "ERASE",
};

/** 命令类型中文说明。 */
export const COMMAND_HINTS: Record<string, string> = {
  require: "环境要求",
  progress: "进度权重",
  call: "内存执行",
  partition: "分区表",
  flash: "写入镜像",
  erase: "擦除分区",
};

/** 按 group 聚合（保持 commands 原顺序；group 数字升序）。 */
export function groupCommands(commands: CommandItem[]): CommandGroupView[] {
  const map = new Map<string, CommandItem[]>();
  for (const command of commands) {
    const list = map.get(command.group);
    if (list) list.push(command);
    else map.set(command.group, [command]);
  }
  const groups: CommandGroupView[] = [];
  for (const [id, list] of map) {
    groups.push({
      id,
      commands: list,
      weight: list.reduce((sum, item) => sum + (item.weight ?? 0), 0),
      imageCount: list.filter((item) => item.image !== null).length,
      productionOnly: list.every((item) => item.productionOnly),
      executable: list.some((item) => (item.weight ?? 0) > 0),
    });
  }
  groups.sort((a, b) => Number(a.id) - Number(b.id));
  return groups;
}

/** 所有 group id（数字升序）。 */
export function groupIds(commands: CommandItem[]): string[] {
  return groupCommands(commands).map((group) => group.id);
}

/** 生产/开发模式下的默认勾选：生产模式全选；开发模式排除全 productionOnly 的组。 */
export function defaultSelectedGroups(commands: CommandItem[], productionMode: boolean): string[] {
  const groups = groupCommands(commands);
  if (productionMode) return groups.map((group) => group.id);
  return groups.filter((group) => !group.productionOnly).map((group) => group.id);
}

/** group 是否允许切换（group 0 锁定；生产模式全锁定；纯生产组在开发模式下锁定）。 */
export function isGroupToggleable(group: CommandGroupView, productionMode: boolean): boolean {
  if (productionMode) return false;
  if (group.id === "0") return false;
  return !group.productionOnly;
}

/** 选中组内实际会执行的命令（开发模式排除 productionOnly）。 */
export function selectedCommands(
  commands: CommandItem[],
  selectedGroups: string[],
  productionMode: boolean,
): CommandItem[] {
  const selected = new Set(selectedGroups);
  return commands.filter(
    (command) => selected.has(command.group) && (productionMode || !command.productionOnly),
  );
}

/** 选中命令的权重和（进度分母）。 */
export function selectedWeight(
  commands: CommandItem[],
  selectedGroups: string[],
  productionMode: boolean,
): number {
  return selectedCommands(commands, selectedGroups, productionMode).reduce(
    (sum, command) => sum + (command.weight ?? 0),
    0,
  );
}

/** 选中命令中带权重的执行步骤数。 */
export function selectedStepCount(
  commands: CommandItem[],
  selectedGroups: string[],
  productionMode: boolean,
): number {
  return selectedCommands(commands, selectedGroups, productionMode).filter(
    (command) => (command.weight ?? 0) > 0,
  ).length;
}

/** 选中命令中的镜像总大小。 */
export function selectedImageBytes(
  commands: CommandItem[],
  selectedGroups: string[],
  productionMode: boolean,
): number {
  return selectedCommands(commands, selectedGroups, productionMode).reduce(
    (sum, command) => sum + (command.imageSize ?? 0),
    0,
  );
}

/** 启动参数 disabledGroups：未选中的 group（排除 "0"）。 */
export function buildDisabledGroups(commands: CommandItem[], selectedGroups: string[]): string[] {
  const selected = new Set(selectedGroups);
  return groupIds(commands).filter((id) => id !== "0" && !selected.has(id));
}

/**
 * 模拟引擎使用的执行计划：权重步骤，按 commands 原顺序。
 * 与真实引擎的 disabledGroups 语义保持一致。
 */
export function buildFlashPlan(
  commands: CommandItem[],
  disabledGroups: string[],
  productionMode: boolean,
): CommandItem[] {
  const disabled = new Set(disabledGroups);
  return commands.filter((command) => {
    if ((command.weight ?? 0) <= 0) return false;
    if (command.group === "0") return false;
    if (disabled.has(command.group)) return false;
    if (!productionMode && command.productionOnly) return false;
    return true;
  });
}
