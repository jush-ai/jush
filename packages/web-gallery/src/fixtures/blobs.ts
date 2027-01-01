import type { AudioWaveform, EditCopies } from '@jush-ai/protocol'
import { isThumbnailableImage, type BlobUrl, type PreviewUrl } from '@jush-ai/web-ui/agent/media-source'
import type { ReadCallChange } from '@jush-ai/web-ui/files/changes'
import type { KeepPicture } from '@jush-ai/web-ui/agent/comments/pictures'

/**
 * The gallery's stand-in for the backend's blob route: fixture files under
 * made-up blob names, for the media a transcript references. A name the
 * gallery does not hold loads nothing, as a missing blob does.
 */
const blobs = new Map<string, string>()
const recordingPoster = 'data:image/webp;base64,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'

/** The pixel size of each image and video the gallery holds, as the backend reads it from its header. */
const sizes = new Map<string, { width: number; height: number }>()

function fixture(ref: string, url: string, size?: { width: number; height: number }): string {
  blobs.set(ref, url)
  if (size)
    sizes.set(ref, size)
  return ref
}

const retina = '/fixtures/preview/screen-retina.png'

/** The fixture media a transcript's specimens reference, by their blob names. */
export const galleryBlobs = {
  /** A 480 × 300 screenshot of the login page. */
  screenshot: fixture('5c'.repeat(32), '/fixtures/preview/photo.png', { width: 480, height: 300 }),
  /** A 360 × 2400 capture of a whole page. */
  fullPage: fixture('9f'.repeat(32), '/fixtures/preview/page-full.png', { width: 360, height: 2400 }),
  /** A 480 × 300 screenshot with a white background, as a phone's settings list. */
  whiteScreen: fixture('7a'.repeat(32), '/fixtures/preview/screen-white.png', { width: 480, height: 300 }),
  /** A 480 × 300 screenshot with a dark background. */
  darkScreen: fixture('8b'.repeat(32), '/fixtures/preview/screen-dark.png', { width: 480, height: 300 }),
  /** A 480 × 300 chart. */
  chart: fixture('3d'.repeat(32), '/fixtures/preview/photo-before.png', { width: 480, height: 300 }),
  /** A 48 × 48 icon, smaller than a preview card. */
  icon: fixture('4e'.repeat(32), '/fixtures/preview/icon-small.png', { width: 48, height: 48 }),
  /** A 2880 × 1800 screenshot taken on a display of two device pixels per page pixel. */
  retina: fixture('2a'.repeat(32), retina, { width: 2880, height: 1800 }),
  /** The same screenshot in an old attachment without display dimensions. */
  unsizedScreenshot: fixture('cf'.repeat(32), retina),
  /** A 40 × 40 icon, smaller than the viewer's smallest window. */
  tinyIcon: fixture('1c'.repeat(32), '/fixtures/preview/icon-tiny.png', { width: 40, height: 40 }),
  /** A 171 × 40 frame of a progress strip. */
  frame: fixture('5e'.repeat(32), '/fixtures/preview/frame-strip.png', { width: 171, height: 40 }),
  /** A 1600 × 300 timeline, wider than a message. */
  timeline: fixture('6b'.repeat(32), '/fixtures/preview/timeline-wide.png', { width: 1600, height: 300 }),
  /** A three-second 320 × 180 recording, as WebM, which every web browser plays. */
  recording: fixture('a7'.repeat(32), '/fixtures/preview/recording.webm', { width: 320, height: 180 }),
  /**
   * A 320 × 180 recording as MP4 whose reference and record carry no size,
   * as when its header was not read: 16:9 until its first frame arrives.
   */
  unsizedRecording: fixture('b8'.repeat(32), '/fixtures/preview/demo.mp4'),
  /** A three-second voice-over as MP3, as `jush audio speech` makes one. */
  voiceOver: fixture('d5'.repeat(32), '/fixtures/preview/welcome.mp3'),
  /** A one-page PDF, for the documents a message carries. */
  guide: fixture('c4'.repeat(32), '/fixtures/preview/guide.pdf'),
  /** A Markdown document: release notes with a list, a table and code. */
  releaseNotes: fixture('d6'.repeat(32), '/fixtures/preview/release-notes.md'),
  /** A ZIP archive, a file no preview shows. */
  archive: fixture('e7'.repeat(32), '/fixtures/preview/app.zip'),
}

/**
 * The pixel size a reference to a gallery blob carries, as `width` and
 * `height`; nothing for one whose size is unknown.
 */
export function galleryBlobSize(ref: string): { width?: number; height?: number } {
  return sizes.get(ref) ?? {}
}

/** A blob name the gallery does not hold: its medium cannot load. */
export const missingBlob = '0e'.repeat(32)

/**
 * Where a blob loads from in the gallery; one it does not hold fails to load
 * at once. Raster images carry `?thumb=<size>` when asked for a thumbnail so
 * the gallery exercises the same `data-full-src` and thumbnail branches as the
 * product.
 */
export const galleryBlobUrl: BlobUrl = (ref, mediaType, thumb) => {
  const url = blobs.get(ref)
  if (!url)
    return 'data:,'
  if (!thumb || !isThumbnailableImage(mediaType) || url.startsWith('data:'))
    return url
  return `${url}${url.includes('?') ? '&' : '?'}thumb=${thumb}`
}

/** The preview of welcome.mp3; the recording itself loads only on play. */
const voice: AudioWaveform = {
  seconds: 3.974,
  levels: [
    157, 227, 226, 214, 134, 16, 86, 222, 232, 224, 94, 226, 202, 135, 17, 6,
    6, 6, 0, 0, 0, 27, 204, 205, 192, 205, 220, 188, 121, 14, 12, 42,
    44, 29, 6, 0, 0, 0, 0, 36, 215, 255, 249, 233, 221, 183, 223, 232,
    221, 194, 67, 12, 37, 29, 2, 158, 218, 222, 137, 37, 20, 140, 230, 182,
    51, 12, 154, 226, 231, 212, 105, 31, 177, 148, 109, 45, 1, 0, 0, 0,
  ],
}

/** The two test recordings show the same color bars; keep one first frame. */
export const galleryPreviewUrl: PreviewUrl = (src, preset) => {
  if (preset === 'waveform')
    return src === blobs.get(galleryBlobs.voiceOver) ? `data:application/json,${encodeURIComponent(JSON.stringify(voice))}` : undefined
  if (src === blobs.get(galleryBlobs.recording) || src === blobs.get(galleryBlobs.unsizedRecording))
    return recordingPoster
  return src.startsWith('/fixtures/preview/') && src.endsWith('.png') ? `${src}?thumb=${preset}` : undefined
}

/**
 * The gallery's stand-in for keeping a picture as a blob of the user's
 * (`KeepPicture`): its address under a made-up name, from its address, as
 * content addressing names bytes, which the blob route then serves.
 */
export const keepGalleryPicture: KeepPicture = async (src) => {
  const ref = [...src].reduce((hash, char) => (hash * 31 + char.charCodeAt(0)) >>> 0, 7).toString(16).padStart(8, '0').repeat(8)
  return { sha256: fixture(ref, src), mediaType: 'image/png' }
}

/** Whether the gallery's blob route holds `ref`, as the user's blobs hold a file they sent. */
export function galleryHoldsBlob(ref: string): boolean {
  return blobs.has(ref)
}

/**
 * The texts the gallery's blob route holds, such as an edit's two sides,
 * each under one made-up name per text, as content addressing names bytes.
 */
const texts = new Map<string, string>()
const textNames = new Map<string, string>()

/** The made-up blob name of `text`, which the gallery holds from then on. */
function textBlob(text: string): string {
  const known = textNames.get(text)
  if (known !== undefined)
    return known
  const name = (textNames.size + 1).toString(16).padStart(64, 'e')
  textNames.set(text, name)
  texts.set(name, text)
  return name
}

/** The copies of an edit from `original` to `modified`, held by the gallery's blobs. */
export function editCopies(original: string, modified: string): EditCopies {
  return { original: textBlob(original), modified: textBlob(modified) }
}

/**
 * Reads an edit's two sides as the product's change view reads them from
 * the blob route; null when the gallery does not hold one of them.
 */
export const readGalleryEdit: ReadCallChange = async (copies) => {
  const original = texts.get(copies.original)
  const modified = texts.get(copies.modified)
  return original === undefined || modified === undefined ? null : { original, modified }
}
