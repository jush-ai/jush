<script setup lang="ts">
import { computed, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import { useElementSize } from '@vueuse/core'
import { md } from '@jush-ai/web-ui/markdown/md'
import { followMathWait, leaveMathWait } from '@jush-ai/web-ui/markdown/math'
import { fitMessageMedia, fitMessageMedium, messagePicture, messagePictures, type MessagePicture } from '@jush-ai/web-ui/markdown/media-run'
import { useMarkdownRenderVersion } from '@jush-ai/web-ui/markdown/render-version'
import CodeBlockCopy from '@jush-ai/web-ui/markdown/CodeBlockCopy.vue'
import { messageLinkMenu, openConversationAside, openMessageLink, pressMessageLink, useMessageFiles, useRenderedFiles } from '@jush-ai/web-ui/markdown/message-files'
import { vLinkMenus, type LinkMenus } from '@jush-ai/web-ui/ui/context-menu'
import type { MessageAttachment, MessageFileTarget, MessagePictures } from '@jush-ai/web-ui/markdown/types'
import type { CodeFile, ReplyPicture } from '@jush-ai/protocol'
import { useMessageAgents } from '@jush-ai/web-ui/agent/agent-links'
import { useTranscript } from '@jush-ai/web-ui/agent/edit-selection'
import AgentLinkMark from '@jush-ai/web-ui/agent/AgentLinkMark.vue'
import { attachmentDrag } from '@jush-ai/web-ui/agent/message-input/copied-message'
import PicturePreview from '@jush-ai/web-ui/ui/PicturePreview.vue'
import { GitCommitHorizontal, Link, MessagesSquare } from '@lucide/vue'
import FileIcon from '@jush-ai/web-ui/files/FileIcon.vue'
import AudioPlayer from '@jush-ai/web-ui/files/AudioPlayer.vue'
import AttachmentCard from '@jush-ai/web-ui/files/AttachmentCard.vue'
import BoardCard from '@jush-ai/web-ui/board/BoardCard.vue'
import ChoicesBlock from '../agent/comments/ChoicesBlock.vue'
import { askedAt, type AskedAnchor } from '../agent/comments/choices'
import CredentialCard from '@jush-ai/web-ui/markdown/CredentialCard.vue'
import { ATTACHMENT_AUDIO_ATTRIBUTE, ATTACHMENT_CARD_ATTRIBUTE, BOARD_CARD_ATTRIBUTE, CHOICES_ATTRIBUTE, CHOICES_MULTIPLE_ATTRIBUTE, CREDENTIAL_CARD_ATTRIBUTE, CREDENTIAL_FIELD_ATTRIBUTE, messageAttachment } from '@jush-ai/web-ui/markdown/render'
import { ICON_PX } from '@jush-ai/web-ui/ui/icon-metrics'
import { REPLY_BLOCK_ATTRIBUTE, REPLY_BLOCK_ID_ATTRIBUTE } from '@jush-ai/web-ui/markdown/reply-block'
import { PageScope, useReplyBlocks, type ReplyBlockCommenting } from '@jush-ai/web-ui/plugins/page'
import { useReplySelectionTools } from '@jush-ai/web-ui/agent/reply-selection'
import { useMediaViewer } from '@jush-ai/web-ui/files/media-viewer'
import { useFailedMedia } from '@jush-ai/web-ui/files/media-reload'
import { useContentScrollers } from '@jush-ai/web-ui/composables/useContentScrollers'
import type { TextArrival } from '@jush-ai/conversation-client'
import { useStreamReveal } from '@jush-ai/web-ui/composables/useStreamReveal'
import { useMarkdownBlocks } from '@jush-ai/web-ui/composables/useMarkdownBlocks'
import { holdIncompleteMarkdown } from '@jush-ai/web-ui/ui/stream-reveal'

// The root is the rendered message; each code block's Copy is teleported into it.
defineOptions({ inheritAttrs: false })

const props = withDefaults(defineProps<{
  /** The reply's text block ID, passed on to reply blocks that take comments. */
  blockId?: string
  content: string
  streaming?: boolean
  /** When each piece of `content` reached the page, so a view that mounts mid-stream fades each from then. */
  arrivals?: readonly TextArrival[]
  /**
   * The files of the device the reply's inline code names, as the backend read
   * them once the reply ended and kept them with it; absent, inline code
   * stays code.
   */
  codeFiles?: readonly CodeFile[]
  /**
   * The pictures of the device the reply shows, with the copy the backend made
   * of each once the reply ended; absent, such a picture shows as a link to
   * its file.
   */
  pictures?: readonly ReplyPicture[]
}>(), {
  streaming: false,
  arrivals: undefined,
  codeFiles: undefined,
  pictures: undefined,
})

const emit = defineEmits<{
  /**
   * After each time the reply's text goes into the page, the first at mount,
   * once its places are drawn too: its cards, players and plugins' blocks
   * come in the next update, still before anything measures it in `nextTick`.
   */
  drawn: []
}>()
// Counts the text's renders: a post watch runs after the update that draws
// the places a render found.
const renders = ref(0)
watch(renders, () => emit('drawn'), { flush: 'post' })

const root = ref<HTMLElement>()
useContentScrollers(root)
const files = useMessageFiles()
/** The part of a text that renders as it will stay: no markdown left half open. */
function settled(text: string): string {
  return holdIncompleteMarkdown(text).visible
}
const { shown, steps } = useStreamReveal(
  () => props.content,
  () => props.streaming,
  settled,
  (text) => markdown.mayLoadOnAppend(text),
  () => props.arrivals,
)

// While the text arrives, and while the rest of it still shows after the stream
// ends, the steps show only what has settled; the last step shows it as it is.
const partial = computed(() => props.streaming || shown.value.length < props.content.length)
const visible = computed(() => (partial.value ? settled(shown.value) : shown.value))

const renderVersion = useMarkdownRenderVersion()
const agents = useMessageAgents()
const viewer = useMediaViewer()
const transcript = useTranscript()
const renderFiles = useRenderedFiles(files)
/** The plugins' reply blocks, which a line of their tag places. */
const replyBlocks = useReplyBlocks()
const replyTools = useReplySelectionTools()
const blockTags = computed(() => [...replyBlocks.value.keys()])
/** A link to a file, a commit or an agent has that object's menu, as the conversation has it when the menu opens. */
const linkMenus: LinkMenus = (link) => messageLinkMenu(link, files(), agents())
// The files the reply's inline code names, by the code that names them, as
// links once the reply is complete and the conversation opens files.
const codeFiles = computed<ReadonlyMap<string, MessageFileTarget> | null>(() =>
  props.streaming || !props.codeFiles?.length || !renderFiles.value?.open
    ? null
    : new Map(props.codeFiles.map((file) => [file.code, { path: file.path, line: file.line }])))

// What the reply keeps of the pictures it shows, by the target that names each.
const pictureCopies = computed<MessagePictures>(() => ({
  copies: new Map(props.pictures?.map((picture) => [picture.target, picture.copy])),
  streaming: props.streaming,
}))

/**
 * A block's render, which follows the highlighter (its arrival and the document's
 * theme) and what it names: its pictures, the files of its code, its agents.
 *
 * A block with no image reads no picture, so a change of the reply's pictures
 * leaves it as it is. The last block of a part of the reply shows the
 * formatting it leaves open as it will be once it closes; the whole reply
 * renders as it was written, as any reader of its Markdown does.
 */
function renderBlock(source: () => string, last: boolean): () => string {
  return () => {
    void renderVersion.value
    const text = source()
    return md.render(text, {
      files: renderFiles.value,
      codeFiles: codeFiles.value,
      ...(text.includes('![') ? { pictures: pictureCopies.value } : {}),
      agents: agents(),
      ...(blockTags.value.length ? { blocks: blockTags.value } : {}),
      ...(last && partial.value ? { partial: true } : {}),
    })
  }
}

/**
 * The places of a render that components fill:
 *
 * - Each code block gets its Copy.
 * - Each link gets its icon (a file's, a commit's or a web page's).
 * - Each attachment block that is a card gets its card.
 * - Each agent link gets its agent's mark and tip.
 * - Each plugin's reply block gets its page's component.
 *
 * A render replaces them; the component of each place moves into the new one and
 * keeps its state, as a code block's Copied.
 */
interface Places {
  codeBlocks: HTMLElement[]
  linkIcons: HTMLElement[]
  agentLinks: HTMLElement[]
  /** The places of audio attachments' inline players. */
  audios: HTMLElement[]
  /** The places of attachment blocks' cards. */
  cards: HTMLElement[]
  /** The places of credential blocks' cards. */
  credentials: HTMLElement[]
  /** The places of task board blocks' cards. */
  boards: HTMLElement[]
  /** The places of questions' choices, whose order numbers them. */
  choices: HTMLElement[]
  /** The places of plugins' reply blocks. */
  blocks: HTMLElement[]
  media: (HTMLImageElement | HTMLVideoElement)[]
}
const codeBlocks = shallowRef<HTMLElement[]>([])
const linkIcons = shallowRef<HTMLElement[]>([])
const agentLinks = shallowRef<HTMLElement[]>([])
const audios = shallowRef<HTMLElement[]>([])
const cards = shallowRef<HTMLElement[]>([])
const credentialCards = shallowRef<HTMLElement[]>([])
const boardCards = shallowRef<HTMLElement[]>([])
const choicesPlaces = shallowRef<HTMLElement[]>([])
const blocks = shallowRef<HTMLElement[]>([])
/** The message's pictures, each a tile with its preview on hover. */
const pictures = shallowRef<MessagePicture[]>([])
/** Each medium's picture, kept while its render shows, so its loaded size stays with it. */
const pictureOf = new WeakMap<Element, MessagePicture>()

// A share resolves its attachments in any order. A newly resolved one must
// not replace the players and restart the downloads of those after it. A
// message can name the same recording more than once.
function keyedMedia<T>(items: readonly T[], address: (item: T) => string) {
  const uses = new Map<string, number>()
  return items.map((item) => {
    const url = address(item)
    const index = uses.get(url) ?? 0
    uses.set(url, index + 1)
    return { item, key: `${index}:${url}` }
  })
}
const pictureTiles = computed(() => keyedMedia(pictures.value, (picture) => picture.src))
const audioPlayers = computed(() => keyedMedia(audios.value, (place) => place.getAttribute(ATTACHMENT_AUDIO_ATTRIBUTE) ?? ''))

/** The places among a block's nodes; the media of `fresh`, new to the page, take their tiles first. */
function placesIn(nodes: readonly ChildNode[], fresh: readonly ChildNode[]): Places {
  const elements = nodes.filter((node) => node instanceof HTMLElement)
  for (const node of fresh) {
    if (node instanceof HTMLElement)
      fitMessageMedia(node)
  }
  const within = (selector: string) => elements.flatMap((element) => [
    ...(element.matches(selector) ? [element] : []),
    ...element.querySelectorAll<HTMLElement>(selector),
  ])
  return {
    codeBlocks: within('.code-block'),
    linkIcons: within('[data-file-icon], [data-commit-icon], [data-conversation-icon], [data-link-icon]'),
    agentLinks: within('[data-agent-link]'),
    audios: within(`[${ATTACHMENT_AUDIO_ATTRIBUTE}]`),
    cards: within(`[${ATTACHMENT_CARD_ATTRIBUTE}]`),
    credentials: within(`[${CREDENTIAL_CARD_ATTRIBUTE}]`),
    boards: within(`[${BOARD_CARD_ATTRIBUTE}]`),
    choices: within(`[${CHOICES_ATTRIBUTE}]`),
    blocks: within(`[${REPLY_BLOCK_ATTRIBUTE}]`),
    media: elements.flatMap((element) => messagePictures(element).map((picture) => picture.element)),
  }
}

const markdown = useMarkdownBlocks({
  root: () => root.value,
  text: () => visible.value,
  streaming: () => props.streaming,
  steps: () => steps.value,
  render: renderBlock,
  describe: placesIn,
  rendered(found) {
    renders.value += 1
    if (root.value)
      followMathWait(root.value)
    codeBlocks.value = found.flatMap((places) => places.codeBlocks)
    linkIcons.value = found.flatMap((places) => places.linkIcons)
    agentLinks.value = found.flatMap((places) => places.agentLinks)
    audios.value = found.flatMap((places) => places.audios)
    cards.value = found.flatMap((places) => places.cards)
    credentialCards.value = found.flatMap((places) => places.credentials)
    boardCards.value = found.flatMap((places) => places.boards)
    choicesPlaces.value = found.flatMap((places) => places.choices)
    blocks.value = found.flatMap((places) => places.blocks)
    pictures.value = found.flatMap((places) => places.media).map((medium) => {
      const picture = pictureOf.get(medium) ?? messagePicture(medium)
      pictureOf.set(medium, picture)
      return picture
    })
  },
})

onBeforeUnmount(() => {
  if (root.value)
    leaveMathWait(root.value)
})

// A render's images and videos take their tile before they paint; one still
// loading takes it again when its size arrives, and every one again when the
// message's width changes.
// Most messages have no tiles. Measuring them on mount forces a layout on
// each scroll that draws another row.
const { width } = useElementSize(computed(() => pictures.value.length ? root.value : null))
watch(width, () => {
  if (root.value)
    fitMessageMedia(root.value)
})

/** The attachment a card's place names, as the conversation has it now; null while the page asks for it. */
function cardAttachment(place: HTMLElement): { id: string; attachment: MessageAttachment | null } {
  const id = place.getAttribute(ATTACHMENT_CARD_ATTRIBUTE) ?? ''
  const lookup = messageAttachment(files(), id)
  return { id, attachment: lookup?.state === 'found' ? lookup.attachment : null }
}

/**
 * A card's click opens the file in the conversation's windows: the file it was uploaded
 * from, as it is now, while that file can be read, and its copy otherwise.
 */
async function openCard(place: HTMLElement): Promise<void> {
  const { id, attachment } = cardAttachment(place)
  const shown = files()
  if (!attachment || !shown)
    return
  // A question that fails is answered as a file that is not there: the copy opens.
  const path = shown.open && shown.attachmentOrigin ? await shown.attachmentOrigin(id, attachment).catch(() => null) : null
  if (path && shown.open)
    shown.open({ path, line: null })
  else
    shown.openAttachment?.(id, attachment)
}

const failedMedia = useFailedMedia()

/** The options a choices block's place offers, and what they ask, read from the reply as an answer is made. */
function choicesProps(place: HTMLElement): { options: string[]; multiple: boolean; asked: () => AskedAnchor | null } {
  const options = JSON.parse(place.getAttribute(CHOICES_ATTRIBUTE) ?? '[]') as string[]
  return {
    options,
    multiple: place.hasAttribute(CHOICES_MULTIPLE_ATTRIBUTE),
    asked: () => (root.value ? askedAt(root.value, place, options) : null),
  }
}

/** The page block a reply block's place names; null for a tag no page draws now. */
function placeBlock(place: HTMLElement) {
  return replyBlocks.value.get(place.getAttribute(REPLY_BLOCK_ATTRIBUTE) ?? '') ?? null
}

/**
 * The props of a reply block's component: its line's id, its facts, null when
 * it has none, how it is shared alone where the page can share, and its
 * commenting bridge where the transcript takes comments.
 */
function blockProps(place: HTMLElement, index: number): {
  id: string
  facts: unknown
  share?: (title: string) => void
  comments?: ReplyBlockCommenting
} {
  const tag = place.getAttribute(REPLY_BLOCK_ATTRIBUTE) ?? ''
  const id = place.getAttribute(REPLY_BLOCK_ID_ATTRIBUTE) ?? ''
  const shown = files()
  const found = shown?.replyBlock?.(tag, id)
  const shareBlock = shown?.shareReplyBlock
  const blockComments = props.blockId && replyTools?.block
    ? replyTools.block(props.blockId, tag, id, index, () => props.streaming)
    : null
  return {
    id,
    facts: found?.state === 'found' ? found.facts : null,
    ...(shareBlock ? { share: (title: string) => shareBlock(tag, id, title) } : {}),
    ...(blockComments ? { comments: blockComments } : {}),
  }
}

function onMediumLoad(event: Event): void {
  failedMedia.onLoaded(event)
  const medium = event.target
  if (!(medium instanceof HTMLImageElement || medium instanceof HTMLVideoElement))
    return
  fitMessageMedium(medium)
  // A picture whose size its render did not know has it now, for its preview's box.
  if (pictureOf.has(medium)) {
    const picture = messagePicture(medium)
    pictureOf.set(medium, picture)
    pictures.value = pictures.value.map((shown) => (shown.element === medium ? picture : shown))
  }
}
</script>

<template>
  <div
    v-bind="$attrs"
    ref="root"
    v-link-menus="linkMenus"
    class="markdown-body select-text"
    :aria-busy="streaming || undefined"
    @click="openMessageLink($event, files(), viewer, agents(), transcript?.pictures)"
    @auxclick="openConversationAside($event, files())"
    @dragstart="attachmentDrag"
    @keydown="pressMessageLink"
    @load.capture="onMediumLoad"
    @loadedmetadata.capture="onMediumLoad"
    @error.capture="failedMedia.onError"
  />
  <Teleport v-for="(block, index) in codeBlocks" :key="index" :to="block">
    <CodeBlockCopy :block="block" />
  </Teleport>
  <Teleport v-for="(place, index) in linkIcons" :key="index" :to="place">
    <FileIcon v-if="place.dataset.fileIcon !== undefined" :name="place.dataset.fileIcon" :is-directory="false" :size="ICON_PX.in28" />
    <GitCommitHorizontal v-else-if="place.dataset.commitIcon !== undefined" :size="ICON_PX.in28" aria-hidden="true" />
    <MessagesSquare v-else-if="place.dataset.conversationIcon !== undefined" :size="ICON_PX.in28" aria-hidden="true" />
    <Link v-else :size="ICON_PX.in28" aria-hidden="true" />
  </Teleport>
  <PicturePreview
    v-for="{ item: picture, key } in pictureTiles"
    :key="key"
    :trigger="picture.element"
    :kind="picture.kind"
    :src="picture.src"
    :size="picture.size"
    :caption="picture.caption"
  />
  <template v-for="(place, index) in blocks" :key="`${place.getAttribute(REPLY_BLOCK_ATTRIBUTE)}:${place.getAttribute(REPLY_BLOCK_ID_ATTRIBUTE)}:${index}`">
    <Teleport v-if="placeBlock(place)" :to="place">
      <PageScope :page="placeBlock(place)!.page" :component="placeBlock(place)!.block.component" :props="blockProps(place, index)" />
    </Teleport>
  </template>
  <Teleport v-for="{ item: place, key } in audioPlayers" :key="key" :to="place">
    <AudioPlayer :src="place.getAttribute(ATTACHMENT_AUDIO_ATTRIBUTE) ?? ''" :name="place.dataset.audioName ?? ''" />
  </Teleport>
  <Teleport v-for="(place, index) in cards" :key="index" :to="place">
    <AttachmentCard
      :file="cardAttachment(place).attachment"
      :openable="files()?.openAttachment !== undefined"
      @open="void openCard(place)"
    />
  </Teleport>
  <Teleport v-for="(place, index) in credentialCards" :key="index" :to="place">
    <CredentialCard
      :name="place.getAttribute(CREDENTIAL_CARD_ATTRIBUTE) ?? ''"
      :field="place.getAttribute(CREDENTIAL_FIELD_ATTRIBUTE)"
      :credentials="files()?.credentials"
    />
  </Teleport>
  <Teleport v-for="(place, index) in boardCards" :key="index" :to="place">
    <BoardCard />
  </Teleport>
  <Teleport v-for="(place, index) in choicesPlaces" :key="index" :to="place">
    <ChoicesBlock :block-id="blockId ?? ''" :number="index + 1" v-bind="choicesProps(place)" />
  </Teleport>
  <AgentLinkMark
    v-for="(link, index) in agentLinks"
    :key="index"
    :element="link"
    :number="Number(link.dataset.agentLink)"
  />
</template>
