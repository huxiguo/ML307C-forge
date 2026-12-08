<script setup lang="ts">
import { computed } from "vue";
import AppIcon from "./AppIcon.vue";
import { formatBytes, formatWeight } from "../lib/format";
import type { PackagePreview } from "../lib/types";

const props = defineProps<{
  preview: PackagePreview | null;
  loading: boolean;
  busy: boolean;
  selectedSteps: number;
  selectedWeight: number;
}>();

defineEmits<{ choose: []; clear: [] }>();

/** 产品标识可能是 "arom|arom-tiny" 这类候选值，用 / 连接展示。 */
const productLabel = computed(() =>
  (props.preview?.product ?? "")
    .split("|")
    .map((part) => part.trim())
    .filter(Boolean)
    .join(" / "),
);

const imageCount = computed(
  () => props.preview?.commands.filter((command) => command.image !== null).length ?? 0,
);

const partitionCount = computed(() => props.preview?.partitions.length ?? 0);

const totalWeight = computed(() => {
  const progress = props.preview?.commands.find(
    (command) => command.command === "progress" && command.name === "weight",
  );
  return typeof progress?.value === "number" ? progress.value : 0;
});

const displayName = computed(() => props.preview?.name ?? "");
</script>

<template>
  <section class="card package-card">
    <header class="card-head">
      <div class="card-heading">
        <span class="card-icon amber"><AppIcon name="folder" :size="16" /></span>
        <div>
          <h2>固件包</h2>
          <p>ASR ABOOT · ZIP</p>
        </div>
      </div>
      <div class="card-head-actions">
        <span v-if="preview" class="chip chip-success tiny">
          <AppIcon name="check" :size="10" /> 已载入
        </span>
        <span v-else class="chip chip-muted tiny">未选择</span>
        <template v-if="preview">
          <button type="button" class="icon-btn" title="更换固件包" :disabled="busy" @click="$emit('choose')">
            <AppIcon name="refresh" :size="14" />
          </button>
          <button type="button" class="icon-btn" title="移除固件包" :disabled="busy" @click="$emit('clear')">
            <AppIcon name="x" :size="14" />
          </button>
        </template>
      </div>
    </header>

    <button
      v-if="!preview"
      type="button"
      class="dropzone"
      :class="{ loading }"
      :disabled="loading || busy"
      @click="$emit('choose')"
    >
      <span class="dropzone-grid" />
      <span class="dropzone-icon">
        <AppIcon name="folder" :size="24" />
        <span class="dropzone-plus"><AppIcon name="arrow-down" :size="11" /></span>
      </span>
      <span class="dropzone-title">{{ loading ? "正在解析固件包…" : "拖入 ZIP 固件包" }}</span>
      <span class="dropzone-hint">
        <template v-if="loading">读取 download.json 与分区表</template>
        <template v-else>或 <em>点击选择文件</em> · 也可拖拽到窗口</template>
      </span>
      <span v-if="loading" class="scanline" />
    </button>

    <template v-else>
      <div class="package-file">
        <span class="zip-badge">ZIP</span>
        <span class="package-name" :title="preview.path">{{ displayName }}</span>
        <span class="package-size mono">{{ formatBytes(preview.sizeBytes) }}</span>
      </div>

      <div class="package-meta">
        <div class="meta-cell">
          <span class="meta-key">产品</span>
          <span class="meta-value" :title="preview.product">
            {{ productLabel || "—" }}
          </span>
        </div>
        <div class="meta-cell">
          <span class="meta-key">版本</span>
          <span class="meta-value mono">{{ preview.version || "—" }}</span>
        </div>
        <div class="meta-cell">
          <span class="meta-key">BootROM</span>
          <span class="meta-value mono">{{ preview.bootromVersion || "—" }}</span>
        </div>
      </div>

      <div class="package-stats">
        <div class="stat">
          <b class="mono">{{ imageCount }}</b>
          <span>镜像</span>
        </div>
        <div class="stat">
          <b class="mono">{{ partitionCount }}</b>
          <span>分区</span>
        </div>
        <div class="stat">
          <b class="mono">{{ selectedSteps }}</b>
          <span>已选步骤</span>
        </div>
        <div class="stat">
          <b class="mono accent">{{ formatWeight(selectedWeight || totalWeight) }}</b>
          <span>总权重</span>
        </div>
      </div>
    </template>
  </section>
</template>
