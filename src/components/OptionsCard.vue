<script setup lang="ts">
import { ref } from "vue";
import AppIcon from "./AppIcon.vue";
import ToggleSwitch from "./ToggleSwitch.vue";
import { BAUD_RATES } from "../lib/constants";
import type { UiOptions } from "../lib/types";

const props = defineProps<{
  modelValue: UiOptions;
  disabled: boolean;
}>();

const emit = defineEmits<{ "update:modelValue": [value: UiOptions] }>();

const advancedOpen = ref(false);

function set<K extends keyof UiOptions>(key: K, value: UiOptions[K]): void {
  emit("update:modelValue", { ...props.modelValue, [key]: value });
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
