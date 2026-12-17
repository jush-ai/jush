<script setup lang="ts">
import GalleryBoard from '../components/GalleryBoard.vue'
import GalleryEmbeddedBoard from '../components/GalleryEmbeddedBoard.vue'
import GallerySection from '../components/GallerySection.vue'
</script>

<template>
  <div class="flex flex-col gap-10">
    <GallerySection
      title="Task Board"
      note="A read-only live table defined by the active project workflow, opened from the rightmost button of the taskbar’s system area (after Agents, Running, Services, and Schedules). Click any column header to sort, click a subagent cell to jump to that subagent’s tab in Agents, or drag the window to dock it beside the conversation."
    >
      <GalleryBoard />
    </GallerySection>
    <GallerySection
      title="Embedded in Reply"
      note="Any reply can embed the live board inline by placing <board /> on its own line. It shares the same live state, sorting, subagent links, and timers as the Task Board window, caps its height with scroll, and offers an Open in Window action in its header."
    >
      <GalleryEmbeddedBoard />
    </GallerySection>
  </div>
</template>
