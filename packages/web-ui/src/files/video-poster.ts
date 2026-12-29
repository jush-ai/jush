// A video in the transcript or a hover card stands for its first frame. It
// gets no `src` at all unless the page must read the frame itself. In
// particular, preload="metadata" can read an entire clip.

import { ref, shallowRef, watch } from 'vue'
import { readPreview, usePreviewUrl, type ThumbnailSize } from '../agent/media-source'
import { mediaReloads } from './media-reload'
import type { PixelSize } from './thumbnail'

/** Size a tile of unknown dimensions by its poster, not the video's default 300 × 150 box. */
const posters = new WeakMap<HTMLVideoElement, PixelSize>()
export function posterSize(video: HTMLVideoElement): PixelSize | undefined {
  return posters.get(video)
}

type Picture = { kind: 'original' | 'image'; url: string } | { kind: 'poster'; url: string; size: PixelSize } | { kind: 'failed' }

/** A still for a video or the picture in a hover card. Wait for placement at a null size. */
export function usePictureSource(
  element: () => HTMLImageElement | HTMLVideoElement | null | undefined,
  src: () => string,
  size: () => ThumbnailSize | 'original' | null,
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
  const kind = () => {
    const tile = element()
    return tile ? (tile instanceof HTMLVideoElement ? 'poster' : 'image') : null
  }
  watch([kind, src, size, retry], ([type, original, preset], _, cleanup) => {
    picture.value = undefined
    if (!type || !original || !preset)
      return
    const controller = new AbortController()
    const { signal } = controller
    let local: string | undefined
    cleanup(() => {
      controller.abort()
      if (local)
        URL.revokeObjectURL(local)
    })
    const url = preset === 'original' ? undefined : preview(original, preset)
    async function read(): Promise<Picture> {
      const response = await readPreview(url, signal)
      if (!response)
        return { kind: 'original', url: original }
      const blob = await response.blob()
      signal.throwIfAborted()
      local = URL.createObjectURL(blob)
      if (type === 'image')
        return { kind: 'image', url: local }
      // The poster knows its own pixels, not those of the original. Only a
      // local fixture without the source-size header is itself the full size.
      const [width, height] = (response.headers.get('x-jush-source-size') ?? '').split('x').map(Number)
      const image = new Image()
      image.src = local
      await image.decode()
      const size = width && height ? { width, height } : { width: image.naturalWidth, height: image.naturalHeight }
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
    if (tile instanceof HTMLVideoElement && ready.kind === 'poster') {
      posters.set(tile, ready.size)
      tile.poster = ready.url
      loaded?.(ready.size)
      tile.dispatchEvent(new Event('load'))
      cleanup(() => {
        posters.delete(tile)
        tile.removeAttribute('poster')
      })
    } else {
      if (tile instanceof HTMLVideoElement)
        tile.preload = 'metadata'
      tile.src = ready.url
      cleanup(() => {
        tile.removeAttribute('src')
        if (tile instanceof HTMLVideoElement)
          tile.load()
      })
    }
  })
}
