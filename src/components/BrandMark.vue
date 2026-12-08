<script setup lang="ts">
import { useId } from "vue";

withDefaults(defineProps<{ size?: number }>(), { size: 40 });

const uid = `bm${useId().replace(/[^a-zA-Z0-9]/g, "")}`;
</script>

<template>
  <svg
    class="brand-mark-svg"
    :width="size"
    :height="size"
    viewBox="0 0 48 48"
    role="img"
    aria-label="GB05 Forge 标志"
  >
    <defs>
      <linearGradient :id="`${uid}-tile`" x1="6" y1="4" x2="42" y2="44" gradientUnits="userSpaceOnUse">
        <stop offset="0" stop-color="#f59e0b" stop-opacity="0.16" />
        <stop offset="0.55" stop-color="#fb923c" stop-opacity="0.07" />
        <stop offset="1" stop-color="#38bdf8" stop-opacity="0.08" />
      </linearGradient>
      <linearGradient :id="`${uid}-brand`" x1="10" y1="8" x2="38" y2="40" gradientUnits="userSpaceOnUse">
        <stop offset="0" stop-color="#fde68a" />
        <stop offset="0.42" stop-color="#fbbf24" />
        <stop offset="1" stop-color="#f97316" />
      </linearGradient>
      <radialGradient :id="`${uid}-glow`" cx="24" cy="24" r="20" gradientUnits="userSpaceOnUse">
        <stop offset="0" stop-color="#f59e0b" stop-opacity="0.5" />
        <stop offset="1" stop-color="#f59e0b" stop-opacity="0" />
      </radialGradient>
    </defs>
    <circle cx="24" cy="24" r="21" :fill="`url(#${uid}-glow)`" opacity="0.55" />
    <rect
      x="3.5"
      y="3.5"
      width="41"
      height="41"
      rx="13.5"
      :fill="`url(#${uid}-tile)`"
      :stroke="`url(#${uid}-brand)`"
      stroke-opacity="0.55"
      stroke-width="1.1"
    />
    <path
      d="M9.5 15.5h3.8M9.5 24h2.8M9.5 32.5h3.8M38.5 15.5h-3.8M38.5 24h-2.8M38.5 32.5h-3.8"
      :stroke="`url(#${uid}-brand)`"
      stroke-opacity="0.42"
      stroke-width="1.3"
      stroke-linecap="round"
    />
    <path d="M24 8.6 34.8 22.7 24 39.4 13.2 22.7z" :fill="`url(#${uid}-brand)`" />
    <path d="M24 8.6 29.8 22.7 24 39.4 18.2 22.7z" fill="#fff" opacity="0.2" />
    <path d="M13.2 22.7h21.6" stroke="#0b0f14" stroke-opacity="0.4" stroke-width="1" />
    <path d="M24 8.6v14.1" stroke="#fff" stroke-opacity="0.3" stroke-width="0.9" />
    <path
      d="M37.4 8.1c.32 1.86 1.12 2.66 2.98 2.98-1.86.32-2.66 1.12-2.98 2.98-.32-1.86-1.12-2.66-2.98-2.98 1.86-.32 2.66-1.12 2.98-2.98z"
      fill="#fde68a"
      opacity="0.95"
    />
    <circle cx="10.8" cy="37.6" r="1.5" fill="#38bdf8" opacity="0.75" />
  </svg>
</template>
