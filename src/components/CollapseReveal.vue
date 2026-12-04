<!-- 折叠体展开/收起的统一过渡容器
     机制: grid-template-rows 0fr→1fr 高度揭示，无需 JS 测量内容高度。
     约束: 裁剪层 .cr-clip 必须自身无 padding/border——本仓库没有全局
     box-sizing: border-box 重置，若裁剪层带 padding，content-box 下
     收起后会残留 padding 高度的空隙。padding 应写在 slot 内的元素上。
     reduced-motion 由 yeli-tokens.css 末尾的全局兜底规则降级为瞬时。 -->
<script setup lang="ts">
defineProps<{ open: boolean }>()
</script>

<template>
  <Transition name="collapse-reveal">
    <div v-if="open" class="collapse-reveal">
      <div class="cr-clip">
        <slot />
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.collapse-reveal {
  display: grid;
  grid-template-rows: 1fr;
}
.cr-clip {
  min-height: 0;
  overflow: hidden;
}
/* 展开走 ease-out（起始加速，高度立即动起来）；收起比展开快约一半 */
.collapse-reveal-enter-active {
  transition: grid-template-rows var(--duration-normal) var(--ease-out),
              opacity var(--duration-normal) var(--ease-out);
}
.collapse-reveal-leave-active {
  transition: grid-template-rows var(--duration-fast) var(--ease-out),
              opacity var(--duration-fast) var(--ease-out);
}
.collapse-reveal-enter-from,
.collapse-reveal-leave-to {
  grid-template-rows: 0fr;
  opacity: 0;
}
</style>
