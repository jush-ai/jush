<script setup lang="ts">
import { computed } from 'vue'
import { transcriptRowOf, useMediaViewer } from '../../files/media-viewer'
import { useTranscript } from '../edit-selection'
import { useMediaAddress } from '../media-source'
import { capsuleMedium } from '../transcript-pictures'
import AttachmentCapsule from './AttachmentCapsule.vue'
import { pressOnKey } from '../../ui/button-events'
import { capsuleOpening } from './capsule-opening'
import { useMessageFiles } from '../../markdown/message-files'
import { useTransfers, type MessageCapsule } from './capsules'

/**
 * A file's capsule where it stands in a message: in the composer's editor,
 * through its node view, and in a sent message as it is drawn
 * (`SentMessage`). A click in the conversation opens the file: a picture or
 * a video in the page's viewer, at its place among the transcript's, or the
 * file on the conversation's device or in the owner's uploads.
 */
const props = defineProps<{
  /** The file as the message's node carries it. */
  saved: MessageCapsule | null
  /** It stands in a message being written, where a click opens nothing. */
  editable: boolean
  selected?: boolean
}>()
const transfers = useTransfers()
/**
 * The file this capsule stands for: as the composer knows it now, or as its
 * node carries it.
 */
const capsule = computed<MessageCapsule | null>(() => props.saved && (transfers?.current(props.saved.id) ?? props.saved))
/** How far the file is on its way, while the composer still carries it. */
const transfer = computed(() => {
  const id = capsule.value?.id
  return id && transfers ? transfers.transfer(id) : undefined
})
// A message being written opens nothing, so only a sent one asks for the
// page's viewer and for where media load from.
const viewer = props.editable ? null : useMediaViewer()
const address = props.editable ? null : useMediaAddress()
const transcript = useTranscript()
const files = useMessageFiles()
const open = computed(() => {
  if (!capsule.value || !address || !viewer)
    return null
  const file = capsule.value
  const current = files()
  const medium = capsuleMedium(file, address, current)
  if (!medium)
    return capsuleOpening(file, current)
  return (event: MouseEvent) => {
    const row = transcriptRowOf(event.currentTarget instanceof Element ? event.currentTarget : null)
    viewer.show({ ...medium, row }, transcript?.pictures, event.currentTarget)
  }
})
</script>

<template>
  <AttachmentCapsule
    v-if="capsule"
    :capsule="capsule"
    :transfer="transfer"
    :selected="selected"
    :retryable="!!transfers?.retry"
    :class="open ? 'cursor-pointer' : ''"
    :role="open ? 'button' : undefined"
    :tabindex="open ? 0 : undefined"
    data-drawn-target
    data-drag-handle
    @click="open?.($event)"
    @keydown="open && pressOnKey($event)"
    @keyup="open && pressOnKey($event)"
    @retry="transfers?.retry?.(capsule.id)"
  />
</template>
