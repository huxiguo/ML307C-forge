<script setup lang="ts">
import { ref } from "vue";
import AppIcon from "./AppIcon.vue";
import ToggleSwitch from "./ToggleSwitch.vue";
import { BAUD_RATES } from "../lib/constants";
import type { DeviceIdUiSegment, UiOptions } from "../lib/types";

const props = defineProps<{
  modelValue: UiOptions;
  disabled: boolean;
}>();

const emit = defineEmits<{ "update:modelValue": [value: UiOptions] }>();

const advancedOpen = ref(false);

function set<K extends keyof UiOptions>(key: K, value: UiOptions[K]): void {
  emit("update:modelValue", { ...props.modelValue, [key]: value });
}

function updateSegment(index: number, patch: Partial<DeviceIdUiSegment>): void {
  const segments = props.modelValue.deviceIdSegments.map((segment, current) =>
    current === index ? { ...segment, ...patch } : segment,
  );
  set("deviceIdSegments", segments);
}

function addSegment(): void {
  const segments = props.modelValue.deviceIdSegments;
  const lastEnd = Number(segments[segments.length - 1]?.end ?? -1);
  const start = Number.isFinite(lastEnd) ? Math.min(lastEnd + 1, 999_999) : 0;
  set("deviceIdSegments", [
    ...props.modelValue.deviceIdSegments,
    {
      port: "",
      start: String(start).padStart(6, "0"),
      end: "999999",
    },
  ]);
}

function removeSegment(index: number): void {
  set(
    "deviceIdSegments",
    props.modelValue.deviceIdSegments.filter((_, current) => current !== index),
  );
}
</script>

<template>
  <section class="card options-card">
    <header class="card-head">
      <div class="card-heading">
        <span class="card-icon cyan"><AppIcon name="sliders" :size="16" /></span>
        <div>
          <h2>烧录设置</h2>
          <p>启动参数 · 即时生效</p>
        </div>
      </div>
      <span v-if="modelValue.productionMode" class="chip chip-amber tiny">生产模式</span>
      <span v-else class="chip chip-muted tiny">开发模式</span>
    </header>

    <div class="options-body" :class="{ disabled }">
      <div class="option-feature" :class="{ on: modelValue.productionMode }">
        <div class="option-feature-text">
          <span class="option-title">生产模式 <span class="tag-pro">PRO</span></span>
          <span class="option-desc">执行全部命令（含生产擦除），引擎不再输出日志</span>
        </div>
        <ToggleSwitch
          :model-value="modelValue.productionMode"
          :disabled="disabled"
          aria-label="生产模式"
          @update:model-value="set('productionMode', $event)"
        />
      </div>

      <div class="option-section device-id-section">
        <div class="device-id-heading">
          <span class="option-caption">设备编号 · 每口独立号段</span>
          <button
            type="button"
            class="device-id-add"
            :disabled="disabled"
            @click="addSegment"
          >
            + 号段
          </button>
        </div>
        <label class="device-id-prefix">
          <span>年份 + 批次</span>
          <input
            :value="modelValue.deviceIdPrefix"
            :disabled="disabled"
            type="text"
            inputmode="numeric"
            maxlength="6"
            aria-label="六位设备编号前缀"
            @input="set('deviceIdPrefix', ($event.target as HTMLInputElement).value)"
          />
          <small>6 位固定前缀，例 261203</small>
        </label>
        <div class="device-id-columns" aria-hidden="true">
          <span>串口</span>
          <span>起始（含）</span>
          <span>结束（含）</span>
          <span />
        </div>
        <div
          v-for="(segment, index) in modelValue.deviceIdSegments"
          :key="index"
          class="device-id-row"
        >
          <input
            :value="segment.port"
            :disabled="disabled"
            type="text"
            maxlength="16"
            placeholder="COM3"
            :aria-label="`第 ${index + 1} 段串口`"
            @input="updateSegment(index, { port: ($event.target as HTMLInputElement).value })"
          />
          <input
            :value="segment.start"
            :disabled="disabled"
            type="text"
            inputmode="numeric"
            maxlength="6"
            :aria-label="`第 ${index + 1} 段起始号码`"
            @input="updateSegment(index, { start: ($event.target as HTMLInputElement).value })"
          />
          <input
            :value="segment.end"
            :disabled="disabled"
            type="text"
            inputmode="numeric"
            maxlength="6"
            :aria-label="`第 ${index + 1} 段结束号码`"
            @input="updateSegment(index, { end: ($event.target as HTMLInputElement).value })"
          />
          <button
            type="button"
            class="device-id-remove"
            :disabled="disabled || modelValue.deviceIdSegments.length <= 1"
            :aria-label="`删除第 ${index + 1} 个编号段`"
            @click="removeSegment(index)"
          >
            ×
          </button>
        </div>
        <p class="device-id-hint">
          每次烧录及重连取一个号；关闭软件后归零。到达段尾停止烧录。
        </p>
      </div>

      <div class="option-section">
        <div class="option-caption">下载通道</div>
        <div class="option-grid">
          <div class="mini-toggle">
            <span>仅 USB 设备</span>
            <ToggleSwitch
              :model-value="modelValue.usbOnly"
              :disabled="disabled"
              aria-label="仅 USB 设备"
              @update:model-value="set('usbOnly', $event)"
            />
          </div>
          <div class="mini-toggle">
            <span>自动启用</span>
            <ToggleSwitch
              :model-value="modelValue.usbAutoEnable"
              :disabled="disabled"
              aria-label="自动启用设备"
              @update:model-value="set('usbAutoEnable', $event)"
            />
          </div>
          <div class="mini-toggle">
            <span>AT 回退</span>
            <ToggleSwitch
              :model-value="modelValue.atFallback"
              :disabled="disabled"
              aria-label="AT 回退"
              @update:model-value="set('atFallback', $event)"
            />
          </div>
          <div class="mini-toggle">
            <span>完成后重启</span>
            <ToggleSwitch
              :model-value="modelValue.completion === 'reboot'"
              :disabled="disabled"
              aria-label="烧录完成后重启设备"
              @update:model-value="set('completion', $event ? 'reboot' : 'none')"
            />
          </div>
        </div>
      </div>

      <div class="option-selects">
        <label class="select-field">
          <span>完成后</span>
          <span class="select-wrap">
            <select
              :value="modelValue.completion"
              :disabled="disabled"
              @change="set('completion', ($event.target as HTMLSelectElement).value as UiOptions['completion'])"
            >
              <option value="none">无动作</option>
              <option value="reboot">重启设备</option>
              <option value="boot">启动系统</option>
            </select>
            <AppIcon name="chevron-down" :size="13" class="select-chevron" />
          </span>
        </label>
        <label class="select-field">
          <span>波特率</span>
          <span class="select-wrap">
            <select
              :value="String(modelValue.baudRate)"
              :disabled="disabled || modelValue.usbOnly"
              @change="set('baudRate', Number(($event.target as HTMLSelectElement).value))"
            >
              <option v-for="rate in BAUD_RATES" :key="rate" :value="String(rate)">{{ rate }}</option>
            </select>
            <AppIcon name="chevron-down" :size="13" class="select-chevron" />
          </span>
        </label>
      </div>

      <div class="option-section">
        <div class="option-caption">日志</div>
        <div class="option-grid">
          <div class="mini-toggle">
            <span>显示日志</span>
            <ToggleSwitch
              :model-value="modelValue.displayLog"
              aria-label="显示日志控制台"
              @update:model-value="set('displayLog', $event)"
            />
          </div>
          <div class="mini-toggle">
            <span>完成后保存</span>
            <ToggleSwitch
              :model-value="modelValue.saveLog"
              :disabled="disabled"
              aria-label="烧录完成后自动保存日志"
              @update:model-value="set('saveLog', $event)"
            />
          </div>
        </div>
      </div>

      <button type="button" class="advanced-toggle" @click="advancedOpen = !advancedOpen">
        <AppIcon name="chevron-right" :size="13" class="advanced-caret" :class="{ open: advancedOpen }" />
        高级选项
        <span class="advanced-hint">{{ advancedOpen ? "收起" : "enableOnce / dump" }}</span>
      </button>
      <Transition name="collapse">
        <div v-if="advancedOpen" class="option-section advanced">
          <div class="mini-toggle">
            <span>仅允许启用一次</span>
            <ToggleSwitch
              :model-value="modelValue.enableOnce"
              :disabled="disabled"
              aria-label="仅允许启用一次"
              @update:model-value="set('enableOnce', $event)"
            />
          </div>
          <div class="mini-toggle">
            <span>Dump 模式</span>
            <ToggleSwitch
              :model-value="modelValue.dumpEnable"
              :disabled="disabled"
              aria-label="Dump 模式"
              @update:model-value="set('dumpEnable', $event)"
            />
          </div>
        </div>
      </Transition>
    </div>
  </section>
</template>
