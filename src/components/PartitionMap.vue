<script setup lang="ts">
import { computed, ref } from "vue";
import AppIcon from "./AppIcon.vue";
import { clampPercent, formatBytes, formatHex } from "../lib/format";
import type { PartitionItem } from "../lib/types";

const props = defineProps<{ partitions: PartitionItem[] }>();

const TYPE_META: Record<string, { label: string; color: string }> = {
  group: { label: "group", color: "#94a3b8" },
  flash: { label: "flash", color: "#38bdf8" },
  ubi: { label: "ubi", color: "#f59e0b" },
  part: { label: "part", color: "#34d399" },
  raw: { label: "raw", color: "#a78bfa" },
};

const hovered = ref<PartitionItem | null>(null);

const flashRoot = computed(() => {
  const external = props.partitions.find((partition) => partition.depth === 1);
  if (external) return external;
  return props.partitions.reduce<PartitionItem | null>((largest, item) => {
    if (!largest || item.size > largest.size) return item;
    return largest;
  }, null);
});

const flashSize = computed(() => {
  if (flashRoot.value && flashRoot.value.size > 0) return flashRoot.value.size;
  const end = props.partitions.reduce((max, item) => Math.max(max, item.start + item.size), 0);
  return end || 1;
});

const segments = computed(() =>
  props.partitions
    .filter((partition) => partition.depth === 2 && partition.size > 0)
    .slice()
    .sort((a, b) => a.start - b.start),
);

const types = computed(() => {
  const unique: string[] = [];
  for (const segment of segments.value) if (!unique.includes(segment.type)) unique.push(segment.type);
  return unique;
});

const ticks = computed(() =>
  [0, 0.25, 0.5, 0.75, 1].map((fraction) => ({
    percent: fraction * 100,
    label: formatHex(Math.round(flashSize.value * fraction)),
  })),
);

const readoutColor = computed(() => {
  if (!hovered.value) return "#64748b";
  return TYPE_META[hovered.value.type]?.color ?? "#a78bfa";
});

function segmentStyle(segment: PartitionItem, index: number): Record<string, string> {
  const width = (segment.size / flashSize.value) * 100;
  if (segment.type === "raw") {
    const hue = 252 + ((index * 17) % 48);
    return {
      flexBasis: `${width}%`,
      background: `linear-gradient(180deg, hsl(${hue} 74% 68%), hsl(${hue} 62% 50%))`,
    };
  }
  const color = TYPE_META[segment.type]?.color ?? "#a78bfa";
  return {
    flexBasis: `${width}%`,
    background: `linear-gradient(180deg, ${color}, color-mix(in srgb, ${color} 62%, #0b0f14))`,
  };
}

function segmentLabel(segment: PartitionItem): string {
  return (segment.size / flashSize.value) * 100 > 7 ? segment.name : "";
}

function segmentColor(segment: PartitionItem): string {
  return TYPE_META[segment.type]?.color ?? "#a78bfa";
}

function usage(partition: PartitionItem): number {
  if (partition.size <= 0) return 0;
  return clampPercent((partition.vsize / partition.size) * 100);
}

function usageLabel(partition: PartitionItem): string {
  if (partition.depth < 2) return "—";
  return `${Math.round(usage(partition))}%`;
}
</script>

<template>
  <div class="part-map">
    <div class="part-head">
      <div class="part-flash">
        <AppIcon name="database" :size="14" />
        <b>Flash 布局</b>
        <span class="mono part-flash-size">{{ formatBytes(flashSize) }}</span>
        <span class="part-flash-count">{{ segments.length }} 分区</span>
      </div>
      <div class="part-readout mono">
        <template v-if="hovered">
          <i class="readout-dot" :style="{ background: readoutColor }" />
          <b>{{ hovered.name }}</b>
          <span class="muted">@ {{ formatHex(hovered.start) }}</span>
          <span class="muted">· {{ formatBytes(hovered.size) }}</span>
        </template>
        <template v-else>
          <AppIcon name="target" :size="12" />
          <span class="muted">悬停查看分区地址</span>
        </template>
      </div>
    </div>

    <div class="partition-bar-wrap">
      <div class="partition-bar">
        <button
          v-for="(segment, index) in segments"
          :key="`${segment.name}-${segment.start}`"
          type="button"
          class="partition-seg"
          :class="{ active: hovered?.name === segment.name && hovered?.start === segment.start }"
          :style="segmentStyle(segment, index)"
          :title="`${segment.name} · ${formatHex(segment.start)} · ${formatBytes(segment.size)}`"
          @mouseenter="hovered = segment"
          @mouseleave="hovered = null"
          @focus="hovered = segment"
          @blur="hovered = null"
        >
          <span class="seg-label">{{ segmentLabel(segment) }}</span>
        </button>
      </div>
      <div class="partition-ruler">
        <span v-for="tick in ticks" :key="tick.label" class="ruler-tick" :style="{ left: `${tick.percent}%` }">
          {{ tick.label }}
        </span>
      </div>
    </div>

    <div class="partition-legend">
      <span v-for="type in types" :key="type" class="legend-item">
        <i :style="{ background: TYPE_META[type]?.color ?? '#a78bfa' }" />
        {{ TYPE_META[type]?.label ?? type }}
      </span>
      <span class="legend-spacer" />
      <span class="legend-tip">比例宽度对应 Flash 地址空间</span>
    </div>

    <div class="partition-table">
      <div class="part-row part-row-head">
        <span class="part-name">分区</span>
        <span class="part-type">类型</span>
        <span class="part-addr">起始地址</span>
        <span class="part-size">容量</span>
        <span class="part-usage">写入占用</span>
      </div>
      <div class="part-rows">
        <div
          v-for="partition in partitions"
          :key="`${partition.name}-${partition.start}`"
          class="part-row"
          :class="{ nested: partition.depth >= 3, active: hovered?.name === partition.name && hovered?.start === partition.start }"
          @mouseenter="hovered = partition"
          @mouseleave="hovered = null"
        >
          <span class="part-name" :style="{ paddingLeft: `${partition.depth * 11}px` }">
            <i class="part-dot" :style="{ background: segmentColor(partition) }" />
            <span class="part-name-text mono">{{ partition.name }}</span>
          </span>
          <span class="part-type">
            <span class="type-badge" :class="`ptype-${partition.type}`">{{ partition.type }}</span>
          </span>
          <span class="part-addr mono">{{ formatHex(partition.start) }}</span>
          <span class="part-size mono">{{ formatBytes(partition.size) }}</span>
          <span class="part-usage">
            <span class="usage-bar"><i :style="{ width: `${usage(partition)}%` }" /></span>
            <span class="usage-text mono">{{ usageLabel(partition) }}</span>
          </span>
        </div>
      </div>
    </div>
  </div>
</template>
