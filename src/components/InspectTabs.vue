<script setup lang="ts">
import { computed, ref } from "vue";
import AppIcon from "./AppIcon.vue";
import CommandTable from "./CommandTable.vue";
import PartitionMap from "./PartitionMap.vue";
import { formatBytes, formatWeight } from "../lib/format";
import type { PackagePreview } from "../lib/types";

const props = defineProps<{
  preview: PackagePreview | null;
  productionMode: boolean;
  selectedGroups: string[];
  selectedSteps: number;
  selectedWeight: number;
  selectedImageBytes: number;
}>();

const emit = defineEmits<{ "toggle-group": [groupId: string] }>();

const activeTab = ref<"commands" | "partitions">("commands");

const commandCount = computed(() => props.preview?.commands.length ?? 0);
const partitionCount = computed(() => props.preview?.partitions.length ?? 0);

const executableCount = computed(
  () => props.preview?.commands.filter((command) => (command.weight ?? 0) > 0).length ?? 0,
);

const flashSize = computed(() => {
  const partitions = props.preview?.partitions ?? [];
  const root = partitions.find((partition) => partition.depth === 1);
  if (root && root.size > 0) return root.size;
  return partitions.reduce((max, partition) => Math.max(max, partition.start + partition.size), 0);
});
</script>

<template>
  <section class="card inspect-card">
    <header class="inspect-head">
      <div class="inspect-tabs" role="tablist" aria-label="固件解析视图">
        <button
          type="button"
          class="inspect-tab"
          :class="{ active: activeTab === 'commands' }"
          role="tab"
          :aria-selected="activeTab === 'commands'"
          @click="activeTab = 'commands'"
        >
          <AppIcon name="list" :size="15" />
          烧录清单
          <span class="tab-badge mono">{{ commandCount }}</span>
        </button>
        <button
          type="button"
          class="inspect-tab"
          :class="{ active: activeTab === 'partitions' }"
          role="tab"
          :aria-selected="activeTab === 'partitions'"
          @click="activeTab = 'partitions'"
        >
          <AppIcon name="database" :size="15" />
          分区布局
          <span class="tab-badge mono">{{ partitionCount }}</span>
        </button>
      </div>

      <div class="inspect-summary" v-if="preview">
        <template v-if="activeTab === 'commands'">
          <span class="summary-item">
            <span class="summary-key">已选步骤</span>
            <b class="mono">{{ selectedSteps }}</b>
            <span class="summary-key">/ {{ executableCount }}</span>
          </span>
          <span class="summary-sep" />
          <span class="summary-item">
            <span class="summary-key">镜像大小</span>
            <b class="mono">{{ formatBytes(selectedImageBytes) }}</b>
          </span>
          <span class="summary-sep" />
          <span class="summary-item">
            <span class="summary-key">权重</span>
            <b class="mono accent">{{ formatWeight(selectedWeight) }}</b>
          </span>
        </template>
        <template v-else>
          <span class="summary-item">
            <span class="summary-key">Flash</span>
            <b class="mono">{{ formatBytes(flashSize) }}</b>
          </span>
          <span class="summary-sep" />
          <span class="summary-item">
            <span class="summary-key">分区</span>
            <b class="mono">{{ partitionCount }}</b>
          </span>
        </template>
      </div>
    </header>

    <div class="inspect-body">
      <div v-if="!preview" class="inspect-empty">
        <span class="inspect-empty-icon"><AppIcon name="layers" :size="26" /></span>
        <b>载入固件包后显示</b>
        <p>烧录清单与 Flash 分区布局将以可视化方式呈现于此。</p>
        <span class="inspect-empty-tags">
          <span>命令组勾选</span>
          <span>分区地址</span>
          <span>权重进度</span>
        </span>
        <div class="ghost-map" aria-hidden="true">
          <i /><i /><i /><i /><i />
        </div>
      </div>
      <Transition v-else name="tab" mode="out-in">
        <CommandTable
          v-if="activeTab === 'commands'"
          key="commands"
          :commands="preview.commands"
          :production-mode="productionMode"
          :selected-groups="selectedGroups"
          @toggle-group="emit('toggle-group', $event)"
        />
        <PartitionMap v-else key="partitions" :partitions="preview.partitions" />
      </Transition>
    </div>
  </section>
</template>
