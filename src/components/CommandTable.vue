<script setup lang="ts">
import { computed, ref, watch } from "vue";
import AppIcon from "./AppIcon.vue";
import { COMMAND_LABELS, groupCommands, isGroupToggleable } from "../lib/commands";
import { formatBytes, formatWeight } from "../lib/format";
import type { CommandItem } from "../lib/types";

const props = defineProps<{
  commands: CommandItem[];
  productionMode: boolean;
  selectedGroups: string[];
}>();

const emit = defineEmits<{ "toggle-group": [groupId: string] }>();

const groups = computed(() => groupCommands(props.commands));
const selected = computed(() => new Set(props.selectedGroups));

/** group 0 为强制前置，默认折叠；其余组展开。 */
const collapsed = ref<Set<string>>(new Set(["0"]));

watch(
  () => props.commands,
  () => {
    collapsed.value = new Set(["0"]);
  },
);

const maxWeight = computed(() => {
  const weights = props.commands.map((command) => command.weight ?? 0);
  return Math.max(...weights, 1);
});

function isCollapsed(groupId: string): boolean {
  return collapsed.value.has(groupId);
}

function toggleCollapse(groupId: string): void {
  const next = new Set(collapsed.value);
  if (next.has(groupId)) next.delete(groupId);
  else next.add(groupId);
  collapsed.value = next;
}

function isSelected(groupId: string): boolean {
  return selected.value.has(groupId);
}

function groupToggleable(groupId: string): boolean {
  const group = groups.value.find((item) => item.id === groupId);
  return group ? isGroupToggleable(group, props.productionMode) : false;
}

function toggleGroup(groupId: string): void {
  if (groupToggleable(groupId)) emit("toggle-group", groupId);
}

function weightWidth(command: CommandItem): string {
  const weight = command.weight ?? 0;
  return `${Math.max(2, (weight / maxWeight.value) * 100)}%`;
}

function valueText(command: CommandItem): string {
  return command.value === null ? "—" : String(command.value);
}
</script>

<template>
  <div class="cmd-table">
    <div class="cmd-groups">
      <section
        v-for="group in groups"
        :key="group.id"
        class="cmd-group"
        :class="{ unselected: !isSelected(group.id), locked: !groupToggleable(group.id) }"
      >
        <header
          class="cmd-group-head"
          :class="{ clickable: groupToggleable(group.id), collapsed: isCollapsed(group.id) }"
          @click="toggleGroup(group.id)"
        >
          <button
            type="button"
            class="group-caret"
            :class="{ open: !isCollapsed(group.id) }"
            :title="isCollapsed(group.id) ? '展开命令' : '收起命令'"
            @click.stop="toggleCollapse(group.id)"
          >
            <AppIcon name="chevron-right" :size="11" />
          </button>
          <span class="checkbox" :class="{ on: isSelected(group.id), locked: !groupToggleable(group.id) }">
            <AppIcon v-if="isSelected(group.id)" name="check" :size="11" />
            <AppIcon v-else-if="!groupToggleable(group.id)" name="lock" :size="10" />
          </span>
          <span class="group-name">组 {{ group.id }}</span>
          <span class="group-sub">{{ group.commands.length }} 命令 · {{ group.imageCount }} 镜像</span>
          <span class="group-weight mono" v-if="group.weight">{{ formatWeight(group.weight) }}</span>
          <span class="group-tag locked" v-if="group.id === '0'">
            <AppIcon name="lock" :size="9" /> 强制前置
          </span>
          <span class="group-tag prod" v-else-if="group.productionOnly && !productionMode">生产专用</span>
          <span class="group-tag locked" v-else-if="productionMode">已锁定</span>
          <span class="group-tag on" v-else-if="isSelected(group.id)">已选择</span>
          <span class="group-tag" v-else>未选择</span>
        </header>
        <div v-if="!isCollapsed(group.id)" class="cmd-rows">
          <div
            v-for="command in group.commands"
            :key="command.index"
            class="cmd-row"
            :class="{ dim: !isSelected(group.id), clickable: groupToggleable(group.id) }"
            @click="toggleGroup(group.id)"
          >
            <span class="cmd-index mono">{{ String(command.index).padStart(2, "0") }}</span>
            <span class="cmd-type" :class="`type-${command.command}`">
              {{ COMMAND_LABELS[command.command] ?? command.command }}
            </span>
            <span class="cmd-target">
              <span v-if="command.image" class="cmd-image mono" :title="command.image">{{ command.image }}</span>
              <template v-if="command.partition">
                <AppIcon name="arrow-right" :size="10" class="cmd-arrow" />
                <span class="cmd-partition mono">{{ command.partition }}</span>
              </template>
              <template v-else-if="command.name">
                <span class="cmd-key">{{ command.name }}</span>
                <span class="cmd-eq">=</span>
                <b class="mono cmd-value">{{ valueText(command) }}</b>
              </template>
              <span v-else class="cmd-value muted">—</span>
            </span>
            <span class="cmd-size mono" :class="{ muted: !command.imageSize }">
              {{ command.imageSize ? formatBytes(command.imageSize) : "—" }}
            </span>
            <span class="cmd-weight">
              <span class="weight-bar"><i :style="{ width: weightWidth(command) }" /></span>
              <span class="mono" :class="{ muted: !command.weight }">
                {{ command.weight ? formatWeight(command.weight) : "—" }}
              </span>
            </span>
          </div>
        </div>
      </section>
    </div>
  </div>
</template>
