<script setup lang="ts">
import { computed, nextTick, ref, watch } from "vue";
import AppIcon from "./AppIcon.vue";
import { MAX_RENDERED_LOGS } from "../lib/constants";
import { copyText } from "../lib/format";
import { highlightText, logsToText, tokenizeMessage } from "../lib/log-utils";
import type { LogEntry, Phase } from "../lib/types";

type FilterKey = "all" | "info" | "success" | "warn" | "error";

const props = defineProps<{ logs: LogEntry[]; phase: Phase }>();
const emit = defineEmits<{ export: []; clear: [] }>();

const filter = ref<FilterKey>("all");
const query = ref("");
const follow = ref(true);
const expanded = ref(false);
const copied = ref(false);
const pausedAt = ref(0);
const listRef = ref<HTMLDivElement | null>(null);

const counts = computed(() => {
  let info = 0;
  let success = 0;
  let warn = 0;
  let error = 0;
  for (const entry of props.logs) {
    if (entry.level === "info" || entry.level === "debug") info += 1;
    else if (entry.level === "success") success += 1;
    else if (entry.level === "warn") warn += 1;
    else if (entry.level === "error") error += 1;
  }
  return { all: props.logs.length, info, success, warn, error };
});

const chips = computed(() => [
  { key: "all" as const, label: "全部", count: counts.value.all },
  { key: "info" as const, label: "信息", count: counts.value.info },
  { key: "success" as const, label: "成功", count: counts.value.success },
  { key: "warn" as const, label: "警告", count: counts.value.warn },
  { key: "error" as const, label: "错误", count: counts.value.error },
]);

const filtered = computed(() => {
  const keyword = query.value.trim().toLowerCase();
  const activeLevel = filter.value;
  return props.logs
    .filter((entry) => {
      if (activeLevel === "info") {
        if (entry.level !== "info" && entry.level !== "debug") return false;
      } else if (activeLevel !== "all" && entry.level !== activeLevel) {
        return false;
      }
      if (!keyword) return true;
      return (
        entry.message.toLowerCase().includes(keyword) ||
        entry.time.toLowerCase().includes(keyword) ||
        entry.locationInfo.toLowerCase().includes(keyword)
      );
    })
    .slice(-MAX_RENDERED_LOGS);
});

/** 预分词，避免模板中重复执行正则。 */
const rows = computed(() =>
  filtered.value.map((entry) => ({ entry, tokens: tokenizeMessage(entry.message) })),
);

const active = computed(
  () => props.phase === "starting" || props.phase === "waiting-device" || props.phase === "flashing",
);

const emptyHint = computed(() => {
  switch (props.phase) {
    case "ready":
      return "固件已解析完成，点击「开始烧录」后日志会实时滚动。";
    case "starting":
    case "waiting-device":
    case "flashing":
      return "引擎正在工作，输出即将出现…";
    case "success":
      return "本次烧录已结束，可复制或导出完整日志。";
    case "error":
      return "查看错误级别日志，定位失败原因。";
    default:
      return "选择固件包并开始烧录后，引擎输出会显示在这里。";
  }
});

const newSincePause = computed(() => {
  if (follow.value || pausedAt.value === 0) return 0;
  return Math.max(0, props.logs.length - pausedAt.value);
});

async function scrollToBottom(): Promise<void> {
  await nextTick();
  const element = listRef.value;
  if (!element) return;
  element.scrollTop = element.scrollHeight;
}

watch(
  () => props.logs.length,
  async (length, previous) => {
    if (follow.value) {
      await scrollToBottom();
    } else if (pausedAt.value === 0) {
      pausedAt.value = previous ?? length;
    }
  },
);

watch([filter, query], async () => {
  if (follow.value) await scrollToBottom();
});

function onScroll(): void {
  const element = listRef.value;
  if (!element) return;
  const distance = element.scrollHeight - element.scrollTop - element.clientHeight;
  if (distance > 64) {
    if (follow.value) {
      follow.value = false;
      pausedAt.value = props.logs.length;
    }
  } else if (!follow.value) {
    follow.value = true;
    pausedAt.value = 0;
  }
}

async function resumeFollow(): Promise<void> {
  follow.value = true;
  pausedAt.value = 0;
  await scrollToBottom();
}

async function toggleFollow(): Promise<void> {
  follow.value = !follow.value;
  pausedAt.value = 0;
  if (follow.value) await scrollToBottom();
}

async function handleCopy(): Promise<void> {
  const ok = await copyText(logsToText(filtered.value));
  if (!ok) return;
  copied.value = true;
  window.setTimeout(() => {
    copied.value = false;
  }, 1600);
}

function shortLocation(location: string): string {
  const match = /Port_#(\d+)\.Hub_#(\d+)/.exec(location);
  if (match) return `P${match[1]}·H${match[2]}`;
  return location.length > 16 ? `${location.slice(0, 14)}…` : location;
}
</script>

<template>
  <section class="log-console" :class="{ expanded, active, idle: !logs.length }">
    <header class="log-head">
      <div class="log-title">
        <span class="console-dot" :class="{ live: active }" />
        <AppIcon name="terminal" :size="15" />
        <b>烧录日志</b>
        <span class="log-count mono">{{ filtered.length }}<i>/</i>{{ logs.length }}</span>
        <span v-if="active" class="live-chip">LIVE</span>
      </div>

      <div class="log-filters">
        <button
          v-for="chip in chips"
          :key="chip.key"
          type="button"
          class="log-filter"
          :class="[chip.key, { active: filter === chip.key }]"
          @click="filter = chip.key"
        >
          {{ chip.label }}
          <span class="num mono">{{ chip.count }}</span>
        </button>
      </div>

      <div class="log-tools">
        <label class="log-search">
          <AppIcon name="search" :size="14" />
          <input v-model="query" type="text" placeholder="搜索日志…" spellcheck="false" aria-label="搜索日志" />
          <button v-if="query" type="button" class="search-clear" aria-label="清空搜索" @click="query = ''">
            <AppIcon name="x" :size="11" />
          </button>
        </label>
        <button
          type="button"
          class="icon-btn"
          :class="{ active: follow }"
          :title="follow ? '自动滚动：开' : '自动滚动：关'"
          @click="toggleFollow"
        >
          <AppIcon name="arrow-down" :size="15" />
        </button>
        <button type="button" class="icon-btn" :title="copied ? '已复制' : '复制筛选后的日志'" @click="handleCopy">
          <AppIcon :name="copied ? 'check' : 'copy'" :size="15" />
        </button>
        <button type="button" class="icon-btn" title="导出日志文件" @click="emit('export')">
          <AppIcon name="download" :size="15" />
        </button>
        <button type="button" class="icon-btn" title="清空日志" @click="emit('clear')">
          <AppIcon name="trash" :size="15" />
        </button>
        <button
          type="button"
          class="icon-btn"
          :title="expanded ? '收起日志' : '展开半屏日志'"
          @click="expanded = !expanded"
        >
          <AppIcon :name="expanded ? 'collapse' : 'expand'" :size="15" />
        </button>
      </div>
    </header>

    <div ref="listRef" class="log-body" @scroll="onScroll">
      <div v-if="!logs.length" class="log-empty">
        <span class="log-empty-art">
          <AppIcon name="terminal" :size="26" />
          <i class="terminal-caret" />
        </span>
        <b>等待引擎日志…</b>
        <p>{{ emptyHint }}</p>
        <span class="log-empty-meta">ENGINE IDLE · 等待任务</span>
      </div>
      <div v-else-if="!filtered.length" class="log-empty small">
        <AppIcon name="search" :size="18" />
        <b>没有匹配的日志行</b>
        <p>尝试切换级别或清空搜索关键词。</p>
      </div>
      <div v-else class="log-rows" role="log" aria-live="polite">
        <div v-for="row in rows" :key="row.entry.id" class="log-row" :class="`level-${row.entry.level}`">
          <span class="log-time mono">{{ row.entry.time }}</span>
          <span class="log-level"><i /></span>
          <span class="log-text">
            <span v-if="row.entry.locationInfo" class="log-location mono" :title="row.entry.locationInfo">
              {{ shortLocation(row.entry.locationInfo) }}
            </span>
            <template v-for="(token, index) in row.tokens" :key="index">
              <span v-if="token.type === 'text'" class="tk-text">
                <template v-for="(segment, segIndex) in highlightText(token.text, query)" :key="segIndex">
                  <mark v-if="segment.hit" class="log-hit">{{ segment.text }}</mark>
                  <template v-else>{{ segment.text }}</template>
                </template>
              </span>
              <span v-else-if="token.type === 'device'" class="tk-device">{{ token.text }}</span>
              <span v-else-if="token.type === 'bracket'" class="tk-bracket">{{ token.text }}</span>
              <span v-else-if="token.type === 'quote'" class="tk-quote">{{ token.text }}</span>
              <span v-else class="tk-arrow">{{ token.text }}</span>
            </template>
          </span>
        </div>
      </div>
    </div>

    <Transition name="jump">
      <div v-if="!follow && filtered.length" class="log-jump">
        <button type="button" class="btn btn-ghost btn-xs" @click="resumeFollow">
          <AppIcon name="arrow-down" :size="13" />
          <template v-if="newSincePause">{{ newSincePause }} 行新日志</template>
          <template v-else>回到底部</template>
        </button>
      </div>
    </Transition>
  </section>
</template>
