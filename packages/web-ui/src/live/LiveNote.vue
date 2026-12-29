<script setup lang="ts">
/**
 * What a live view says, quietly over its last picture, while it waits for
 * its device or connects again. Its caller puts it at the top or the bottom.
 */
defineProps<{ label: string }>()
</script>

<template>
  <div role="status" class="pointer-events-none absolute inset-x-0 flex justify-center p-2">
    <span class="rounded-md bg-surface px-2 py-1 text-[12px] text-fg-subtle shadow-float">{{ label }}</span>
  </div>
</template>
