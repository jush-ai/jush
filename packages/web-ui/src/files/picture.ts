/** A card and a viewer share the same ladder. The last decoded picture
 * owns its URL until the next one replaces it, not just until a request
 * starts. The original is always the identity, including for Copy and Save. */
import { computed, nextTick, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { PREVIEW_SIZES } from '@jush-ai/protocol'
import { readPreview, usePreviewUrl, type ThumbnailSize } from '../agent/media-source'
import { requestOriginal } from './download'
import { mediaReloads } from './media-reload'
import { previewSourceSize, type PictureTile, type PixelSize } from './thumbnail'

export type Detail = ThumbnailSize | 'original'
const largest = PREVIEW_SIZES[PREVIEW_SIZES.length - 1]!

/** The displayed long edge in device pixels. Only a deliberate zoom can
 * go past the presets. At actual size the exact source pixels matter. */
export function pictureDetail(pixels: number): ThumbnailSize
export function pictureDetail(pixels: number, zoom: number | undefined): Detail
export function pictureDetail(pixels: number, zoom?: number): Detail {
  if (zoom !== undefined && (pixels > largest[1] || zoom >= 1))
    return 'original'
  return PREVIEW_SIZES.find(([, side]) => side >= pixels)?.[0] ?? largest[0]
}

/** An old picture may have only proportions. Give it room to zoom before
 * its real dimensions arrive, without putting the estimate in a title. */
export function proportions(pixels: PixelSize): PixelSize {
  const scale = largest[1] / Math.max(pixels.width, pixels.height)
  return { width: pixels.width * scale, height: pixels.height * scale }
}

interface Decoded extends PictureTile {
  size: PixelSize | null
  request: string
  rank: number
}

export function usePicture(
  source: () => string,
  active: () => boolean | null,
  detail: () => Detail | null,
  tile: () => PictureTile | undefined,
  mode: 'card' | 'viewer',
  failed: () => void,
) {
  const preview = usePreviewUrl()
  // Leave a device file, vector, outside address or browser-only format to
  // the native element. In particular, don't fetch outside URLs with CORS.
  const progressive = computed(() => active() !== null && !!source() && !!preview(source(), largest[0]))
  const request = computed(() => {
    const preset = active() && progressive.value ? detail() : null
    return !preset ? null : preset === 'original' ? source() : preview(source(), preset)
  })
  // Undefined before the first answer, null if only the tile is available.
  const decoded = shallowRef<Decoded | null>()
  const visible = computed(() => decoded.value ?? tile())
  const url = computed(() => progressive.value ? visible.value?.url : source())
  const retry = ref(0)
  let missed = false
  watch(mediaReloads, () => {
    if (missed)
      retry.value++
  })

  function release(): void {
    const last = decoded.value
    decoded.value = undefined
    if (last)
      void nextTick(() => URL.revokeObjectURL(last.url))
  }
  watch(source, release, { flush: 'sync' })
  onScopeDispose(release)

  // Only the watch flushed by this gesture can claim it. A resize or a
  // later reload can reach the same detail level without a user action.
  let zoomed: string | undefined
  function zoom(event: Event): void {
    if (event.isTrusted && detail() === 'original') {
      zoomed = source()
      void nextTick(() => { zoomed = undefined })
    }
  }

  async function load(original: string, url: string, preset: Detail, signal: AbortSignal): Promise<Decoded | undefined> {
    let response = preset === 'original' ? null : await readPreview(url, signal)
    const full = !response || response.headers.get('x-jush-original') === '1'
    if (!response) {
      if (mode === 'card')
        return
      response = await (preset === 'original' && zoomed === original
        ? requestOriginal(original, signal) : fetch(original, { signal }))
      if (!response.ok)
        throw new Error(`Picture failed: ${response.status}`)
    }
    const blob = await response.blob()
    signal.throwIfAborted()
    const image = new Image()
    const local = URL.createObjectURL(blob)
    try {
      image.src = local
      await image.decode()
      signal.throwIfAborted()
      const pixels = { width: image.naturalWidth, height: image.naturalHeight }
      const size = full ? pixels : previewSourceSize(response)
      return { url: local, pixels, size, request: url, rank: full ? Infinity : rank(preset) }
    } catch (error) {
      URL.revokeObjectURL(local)
      throw error
    }
  }

  function rank(preset: Detail): number {
    return preset === 'original' ? Infinity : PREVIEW_SIZES.findIndex(([key]) => key === preset)
  }

  // A late source size and the matching scale must land together before
  // picking the next preset. Otherwise a fitted picture can look zoomed.
  watch([source, request, retry], ([src, url], _, cleanup) => {
    if (!url) {
      if (mode === 'card' && !active())
        release()
      return
    }
    const wanted = detail()
    const shown = decoded.value
    if (!wanted || (shown && (shown.request === url || shown.rank >= rank(wanted))))
      return
    missed = false
    const controller = new AbortController()
    cleanup(() => controller.abort())
    void load(src, url, wanted, controller.signal).then((next) => {
      if (controller.signal.aborted) {
        if (next)
          URL.revokeObjectURL(next.url)
        return
      }
      if (!next) {
        decoded.value ??= null
        return
      }
      const last = decoded.value
      // The source is the same even if the next preset comes from an
      // older peer that doesn't report the original's dimensions.
      next.size ??= last?.size ?? null
      decoded.value = next
      if (last)
        void nextTick(() => URL.revokeObjectURL(last.url))
    }, () => {
      if (controller.signal.aborted)
        return
      missed = true
      decoded.value ??= null
      if (!visible.value)
        failed()
    })
  }, { immediate: true, flush: 'post' })
  const measured = computed(() => decoded.value === undefined ? null : visible.value?.pixels)
  return { url, progressive, visible, measured, zoom, size: computed(() => decoded.value?.size) }
}
