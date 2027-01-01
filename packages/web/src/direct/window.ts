import { UPLOAD_CHUNK_BYTES } from '@jush-ai/protocol'

/** A relay can hand off a picture at any byte. Align the following windows
 * to the page's cache, stopping at the end of this response. */
export function windowEnd(offset: number, end: number): number {
  return Math.min(end, offset + UPLOAD_CHUNK_BYTES - offset % UPLOAD_CHUNK_BYTES)
}

export function windowRange(offset: number, end: number): string {
  return `bytes=${offset}-${end - 1}`
}

/** Neither a relay nor a local HTTP response can be trusted to end at its
 * declared length. The caller checks the size against its own request and
 * supplies the transport's cancellation, progress and timeout policy. */
export async function exactBytes(
  body: ReadableStream<Uint8Array>, length: number,
  read: (reader: ReadableStreamDefaultReader<Uint8Array>) => ReturnType<ReadableStreamDefaultReader<Uint8Array>['read']>,
  progress?: (used: number) => void,
): Promise<Uint8Array<ArrayBuffer>> {
  const reader = body.getReader()
  const bytes = new Uint8Array(length)
  let used = 0
  try {
    for (;;) {
      const chunk = await read(reader)
      if (chunk.done) {
        if (used !== length)
          throw new Error('The window ended early')
        return bytes
      }
      if (!chunk.value.length || used + chunk.value.length > length)
        throw new Error('The window has an invalid length')
      bytes.set(chunk.value, used)
      used += chunk.value.length
      progress?.(used)
    }
  } finally {
    void reader.cancel().catch(() => {})
  }
}
