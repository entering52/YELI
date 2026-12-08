<!-- 设置中心线性图标（2026-12-08 UI 优化 Step 2，任务 4）
     与 views/settings/settingsTabs.ts 同一规范：256×256 画布、单色线性（stroke="currentColor"）、stroke-width=16、圆角端点。
     替换设置中心里原先的原生彩色 Emoji（Windows 下会缺字成方块 ▯，且与线性图标风格不统一）。
     用内联 <svg> 渲染（不走 v-html，vhtml-provenance.test.mjs 无需登记）；颜色跟随文字色，可被父元素的 color 控制。
     新增图标：在上面的类型联合与下面的 v-if 链各加一项即可。 -->
<script setup lang="ts">
export type SettingsLineIconName =
  | 'moon' | 'chart' | 'search' | 'sparkle' | 'trash' | 'book' | 'mirror'
  | 'bookmark' | 'scale' | 'nodes' | 'warning'

withDefaults(defineProps<{ name: SettingsLineIconName; size?: number }>(), { size: 14 })
</script>

<template>
  <svg
    class="sli"
    viewBox="0 0 256 256"
    :width="size"
    :height="size"
    fill="none"
    stroke="currentColor"
    stroke-width="16"
    stroke-linecap="round"
    stroke-linejoin="round"
    aria-hidden="true"
    focusable="false"
  >
    <!-- 此刻心境：弦月 -->
    <path v-if="name === 'moon'" d="M208 140A88 88 0 1 1 116 48a68 68 0 0 0 92 92Z" />
    <!-- 统计：三根柱 -->
    <template v-else-if="name === 'chart'">
      <rect x="40" y="128" width="40" height="88" rx="6" />
      <rect x="108" y="64" width="40" height="152" rx="6" />
      <rect x="176" y="104" width="40" height="112" rx="6" />
    </template>
    <!-- 检索：放大镜 -->
    <template v-else-if="name === 'search'">
      <circle cx="112" cy="112" r="72" />
      <line x1="164" y1="164" x2="216" y2="216" />
    </template>
    <!-- 梦中感悟：四角星 -->
    <path v-else-if="name === 'sparkle'" d="M128 32 152 104 224 128 152 152 128 224 104 152 32 128 104 104Z" />
    <!-- 删除：垃圾桶 -->
    <path v-else-if="name === 'trash'" d="M216 56H40m136 0v152a8 8 0 0 1-8 8H88a8 8 0 0 1-8-8V56M96 56V40a8 8 0 0 1 8-8h48a8 8 0 0 1 8 8v16" />
    <!-- 记忆册：书本 -->
    <template v-else-if="name === 'book'">
      <rect x="56" y="32" width="144" height="192" rx="12" />
      <line x1="96" y1="32" x2="96" y2="224" />
      <line x1="128" y1="88" x2="168" y2="88" />
      <line x1="128" y1="128" x2="168" y2="128" />
    </template>
    <!-- 自我反思：镜子 -->
    <template v-else-if="name === 'mirror'">
      <ellipse cx="128" cy="104" rx="64" ry="72" />
      <line x1="128" y1="176" x2="128" y2="224" />
      <line x1="96" y1="224" x2="160" y2="224" />
    </template>
    <!-- 核心画像（置顶）：书签 -->
    <path v-else-if="name === 'bookmark'" d="M64 40h128a8 8 0 0 1 8 8v176l-72-48-72 48V48a8 8 0 0 1 8-8Z" />
    <!-- 被遗忘权：天平 -->
    <template v-else-if="name === 'scale'">
      <line x1="128" y1="40" x2="128" y2="216" />
      <line x1="80" y1="216" x2="176" y2="216" />
      <line x1="48" y1="80" x2="208" y2="80" />
      <path d="M48 80 20 152a28 28 0 0 0 56 0Z" />
      <path d="M208 80l-28 72a28 28 0 0 0 56 0Z" />
    </template>
    <!-- 语义嵌入：向量节点 -->
    <template v-else-if="name === 'nodes'">
      <circle cx="64" cy="128" r="24" />
      <circle cx="192" cy="64" r="24" />
      <circle cx="192" cy="192" r="24" />
      <line x1="86" y1="116" x2="170" y2="76" />
      <line x1="86" y1="140" x2="170" y2="180" />
    </template>
    <!-- 危险操作区：警示三角 -->
    <template v-else-if="name === 'warning'">
      <path d="M128 40 224 208H32Z" />
      <line x1="128" y1="108" x2="128" y2="148" />
      <line x1="128" y1="176" x2="128" y2="177" />
    </template>
  </svg>
</template>

<style scoped>
.sli {
  flex-shrink: 0;
  vertical-align: -0.125em;
}
</style>
