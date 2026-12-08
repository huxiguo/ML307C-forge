<script setup lang="ts">
import { computed } from "vue";
import AppIcon from "./AppIcon.vue";
import DeviceCard from "./DeviceCard.vue";
import { STEPS } from "../lib/constants";
import { formatDuration, formatPercent, formatWeight } from "../lib/format";
import type { Device, PackagePreview, Phase } from "../lib/types";

const props = defineProps<{
  preview: PackagePreview | null;
  phase: Phase;
  engineLoaded: boolean;
  devices: Device[];
  selectedSteps: number;
  selectedWeight: number;
  progress: number;
  elapsedMs: number;
  autoEnable: boolean;
  productionMode: boolean;
  errorMessage: string | null;
}>();

const emit = defineEmits<{
  choose: [];
  start: [];
  stop: [];
  restart: [];
  "enable-device": [path: string];
  "save-trainings": [];
}>();

interface PhaseMeta {
  badge: string;
  tone: "idle" | "ready" | "starting" | "success" | "stopped" | "error";
  title: string;
  description: string;
}

const meta = computed<PhaseMeta>(() => {
  switch (props.phase) {
    case "loading-package":
      return {
        badge: "解析固件包",
        tone: "starting",
        title: "正在解析固件包",
        description: "解压 download.json，读取命令组、镜像与分区表…",
      };
    case "ready":
      return {
        badge: "固件就绪",
        tone: "ready",
        title: "固件已就绪",
        description: "确认烧录清单与设备设置，接入设备后点击「开始烧录」。",
      };
    case "starting":
      return {
        badge: "启动引擎",
        tone: "starting",
        title: "引擎启动中",
        description: "正在装载 aboot.dll 并进入 upgrade 模式，请稍候…",
      };
    case "waiting-device":
      return {
        badge: "等待设备",
        tone: "starting",
        title: "等待设备接入",
        description: "请将设备置于下载模式并插入 USB。若设备已开机，可尝试 AT 回退。",
      };
    case "flashing":
      return {
        badge: "写入镜像",
        tone: "starting",
        title: "正在写入设备",
        description: "擦除、写入并校验分区，请勿断开 USB 连接。",
      };
    case "success":
      return {
        badge: "烧录完成",
        tone: "success",
        title: "烧录完成",
        description: "全部设备写入成功，设备可安全断开或已按设置自动启动。",
      };
    case "stopped":
      return {
        badge: "已停止",
        tone: "stopped",
        title: "烧录已停止",
        description: "引擎已停止，设备恢复离线状态，可重新开始烧录。",
      };
    case "error":
      return {
        badge: "异常",
        tone: "error",
        title: "烧录失败",
        description: props.errorMessage ?? "引擎返回错误，请查看日志中的失败原因。",
      };
    case "idle":
    default:
      return {
        badge: "待机",
        tone: "idle",
        title: "尚未载入固件包",
        description: "从左侧选择 ASR Aboot 固件 ZIP，锻造流程将自动解析烧录清单与分区布局。",
      };
  }
});

const busy = computed(
  () => props.phase === "starting" || props.phase === "waiting-device" || props.phase === "flashing",
);

const stepIndex = computed(() => {
  switch (props.phase) {
    case "loading-package":
      return 0;
    case "ready":
      return 1;
    case "starting":
      return 1;
    case "waiting-device":
      return 2;
    case "flashing":
      return 3;
    case "success":
      return 4;
    case "stopped":
    case "error":
      return 3;
    case "idle":
    default:
      return 0;
  }
});

const allDone = computed(() => props.phase === "success");

const percentLabel = computed(() => {
  const value = props.progress;
  return value > 0 && value < 10 ? formatPercent(value, 1) : formatPercent(value, 0);
});

const showTimer = computed(
  () =>
    props.elapsedMs > 0 &&
    ["starting", "waiting-device", "flashing", "success", "stopped"].includes(props.phase),
);

const canStart = computed(() => Boolean(props.preview) && props.engineLoaded);

const primary = computed(() => {
  switch (props.phase) {
    case "success":
      return { label: "再次烧录", icon: "refresh", disabled: false, kind: "primary" as const };
    case "stopped":
    case "error":
      return { label: "重新烧录", icon: "refresh", disabled: !canStart.value, kind: "primary" as const };
    case "loading-package":
      return { label: "解析中…", icon: "refresh", disabled: true, kind: "primary" as const };
    case "idle":
      return { label: "选择固件包", icon: "folder", disabled: false, kind: "primary" as const };
    default:
      return { label: "开始烧录", icon: "zap", disabled: !canStart.value, kind: "primary" as const };
  }
});

const primaryHint = computed(() => {
  if (props.phase === "idle") return "选择 zip 固件包";
  if (!props.preview) return "请先选择固件包";
  if (!props.engineLoaded) return "引擎未加载，无法开始烧录";
  return "开始烧录";
});

function onPrimary(): void {
  switch (props.phase) {
    case "idle":
      emit("choose");
      break;
    case "success":
      emit("restart");
      break;
    case "loading-package":
      break;
    default:
      emit("start");
  }
}

const canEnableManually = computed(() => !props.autoEnable);
</script>

<template>
  <section class="card stage-card" :class="[`phase-${phase}`, `tone-${meta.tone}`]">
    <span class="stage-glow" />
    <header class="stage-head">
      <div class="stage-heading">
        <div class="stage-eyebrow">
          <span class="stage-badge">STEP {{ Math.min(stepIndex + 1, 5) }}<i>/5</i></span>
          <span class="stage-state" :class="`state-${meta.tone}`">{{ meta.badge }}</span>
          <span v-if="productionMode" class="stage-pro">PRO</span>
          <span v-if="showTimer" class="stage-timer mono">
            <AppIcon name="clock" :size="12" />{{ formatDuration(elapsedMs) }}
          </span>
        </div>
        <h1 class="stage-title">{{ meta.title }}</h1>
        <p class="stage-desc">{{ meta.description }}</p>
      </div>
      <div class="stage-actions">
        <button
          v-if="busy"
          type="button"
          class="btn btn-danger btn-xl"
          @click="emit('stop')"
        >
          <AppIcon name="stop" :size="15" />
          <span>停止烧录</span>
        </button>
        <button
          v-else
          type="button"
          class="btn btn-primary btn-xl"
          :disabled="primary.disabled"
          :title="primary.disabled ? primaryHint : primary.label"
          @click="onPrimary"
        >
          <AppIcon :name="primary.icon" :size="17" :class="{ spin: phase === 'loading-package' }" />
          <span>{{ primary.label }}</span>
          <span v-if="phase === 'ready'" class="btn-shortcut mono">ENTER</span>
        </button>
      </div>
    </header>

    <ol class="stage-steps">
      <li
        v-for="(step, index) in STEPS"
        :key="step.title"
        class="stage-step"
        :class="{
          done: index < stepIndex || (allDone && index === STEPS.length - 1),
          active: index === stepIndex && !allDone,
          pending: index > stepIndex,
        }"
      >
        <span class="step-node">
          <AppIcon v-if="index < stepIndex || (allDone && index === STEPS.length - 1)" name="check" :size="11" />
          <template v-else>{{ index + 1 }}</template>
        </span>
        <span class="step-copy">
          <b>{{ step.title }}</b>
          <em>{{ step.hint }}</em>
        </span>
        <span v-if="index < STEPS.length - 1" class="step-line" />
      </li>
    </ol>

    <div class="progress-block">
      <div class="progress-top">
        <span class="progress-label"><AppIcon name="activity" :size="13" /> 全局进度</span>
        <span class="progress-value mono" :class="{ glow: busy }">{{ percentLabel }}</span>
      </div>
      <div class="progress-track" :class="{ active: busy, done: phase === 'success' }">
        <div class="progress-fill" :style="{ width: `${progress}%` }">
          <span v-if="busy" class="progress-sheen" />
        </div>
      </div>
      <div class="progress-meta">
        <span class="meta-pill">
          <AppIcon name="layers" :size="12" /> 已选 {{ selectedSteps }} 步
          <i>·</i> 权重 {{ formatWeight(selectedWeight) }}
        </span>
        <span class="meta-pill" v-if="devices.length">
          <AppIcon name="usb" :size="12" /> {{ devices.length }} 台设备
        </span>
        <span class="meta-pill muted" v-else>
          <AppIcon name="plug" :size="12" />
          {{ preview ? "等待设备接入" : "选择固件包开始" }}
        </span>
      </div>
    </div>

    <div class="stage-alert" v-if="phase === 'error' && errorMessage">
      <AppIcon name="alert-triangle" :size="15" />
      <span>{{ errorMessage }}</span>
    </div>

    <div class="stage-result" v-if="phase === 'success'">
      <span class="result-check"><AppIcon name="check" :size="15" /></span>
      <div class="result-copy">
        <b>全部设备烧录成功</b>
        <span>所有选中分区写入并校验完成</span>
      </div>
      <button type="button" class="btn btn-ghost btn-sm" @click="emit('save-trainings')">
        <AppIcon name="save" :size="14" /> 保存设备顺序
      </button>
    </div>

    <div class="devices-block">
      <div class="devices-head">
        <span class="devices-title">
          <AppIcon name="usb" :size="14" /> 设备
          <span class="count-badge">{{ devices.length }}</span>
        </span>
        <span class="devices-hint">
          <template v-if="autoEnable && preview">USB 自动启用已开启</template>
          <template v-else-if="preview">手动启用模式</template>
          <template v-else>未开始</template>
        </span>
      </div>
      <div v-if="devices.length" class="device-list">
        <DeviceCard
          v-for="device in devices"
          :key="device.id"
          :device="device"
          :total-weight="selectedWeight"
          :can-enable="canEnableManually"
          @enable="emit('enable-device', $event)"
        />
      </div>
      <div v-else class="device-empty">
        <span class="empty-radar"><i /><i /><i /><span /></span>
        <div class="empty-copy">
          <b>{{ preview ? "等待设备接入…" : "尚未载入固件包" }}</b>
          <p>
            {{
              preview
                ? "将设备置于下载模式并插入 USB 下载口；引擎会自动接管串口并开始烧录。"
                : "选择固件包后，这里将显示每台设备的连接状态与烧录进度。"
            }}
          </p>
        </div>
      </div>
    </div>
  </section>
</template>
