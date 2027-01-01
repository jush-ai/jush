// A video in the transcript or a hover card stands for its first frame. It
// gets no `src` at all unless the page must read the frame itself. In
// particular, preload="metadata" can read an entire clip.

import { ref, shallowRef, watch } from 'vue'
import { readPreview, usePreviewUrl, type ThumbnailSize } from '../agent/media-source'
import { mediaReloads } from './media-reload'
import { previewSourceSize, type PixelSize } from './thumbnail'

/** Size a tile of unknown dimensions by its poster, not the video's default 300 × 150 box. */
const posters = new WeakMap<HTMLVideoElement, PixelSize>()
export function posterSize(video: HTMLVideoElement): PixelSize | undefined {
  return posters.get(video)
}

type Picture = { kind: 'original'; url: string } | { kind: 'poster'; url: string; size: PixelSize } | { kind: 'failed' }

/** A video still. Wait for placement at a null size. */
export function useVideoPoster(
  element: () => HTMLVideoElement | null,
  src: () => string,
  size: () => ThumbnailSize | null,
  loaded?: (size: PixelSize) => void,
): void {
  const preview = usePreviewUrl()
  const retry = ref(0)
  const picture = shallowRef<Picture>()
  watch(mediaReloads, () => {
    if (picture.value?.kind === 'failed')
      retry.value++
  })
  // Streaming the next attachment can replace every node in its block.
  // Keep the request and decoded frame until the *source* changes.
  watch([() => !!element(), src, size, retry], ([shown, original, preset], _, cleanup) => {
    picture.value = undefined
    if (!shown || !original || !preset)
      return
    const controller = new AbortController()
    const { signal } = controller
    let local: string | undefined
    cleanup(() => {
      controller.abort()
      if (local)
        URL.revokeObjectURL(local)
    })
    const url = preview(original, preset)
    async function read(): Promise<Picture> {
      const response = await readPreview(url, signal)
      if (!response)
        return { kind: 'original', url: original }
      const blob = await response.blob()
      signal.throwIfAborted()
      local = URL.createObjectURL(blob)
      // The poster knows its own pixels, not those of the original. Only a
      // local fixture without the source-size header is itself the full size.
      const image = new Image()
      image.src = local
      await image.decode()
      const size = previewSourceSize(response) ?? { width: image.naturalWidth, height: image.naturalHeight }
      return { kind: 'poster', url: local, size }
    }
    void read().then((ready) => {
      if (!signal.aborted)
        picture.value = ready
    }, () => {
      if (!signal.aborted)
        picture.value = { kind: 'failed' }
    })
  }, { immediate: true })
  watch([element, picture], ([tile, ready], _, cleanup) => {
    if (!tile || !ready)
      return
    if (ready.kind === 'failed') {
      tile.dispatchEvent(new Event('error'))
      return
    }
    if (ready.kind === 'poster') {
      posters.set(tile, ready.size)
      tile.poster = ready.url
      loaded?.(ready.size)
      tile.dispatchEvent(new Event('load'))
      cleanup(() => {
        posters.delete(tile)
        tile.removeAttribute('poster')
      })
    } else {
      tile.preload = 'metadata'
      tile.src = ready.url
      cleanup(() => {
        tile.removeAttribute('src')
        tile.load()
      })
    }
  })
}
