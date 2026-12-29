/** Text pieces of one page lane, for the page and the product-check log. */
import { inflateSync } from 'fflate'
import { BINARY_FLAG, DEFLATE, DEFLATE_NEXT, LANE_PIECE_BYTES, PIECE_CODING } from '@jush-agent/protocol'

export class PagePieces {
  private dictionary: Uint8Array | undefined

  clear(): void {
    this.dictionary = undefined
  }

  /** Restores the piece before assembly, or returns null for a protocol error. */
  decode(flags: number, body: Uint8Array): Uint8Array<ArrayBuffer> | null {
    const coding = flags & PIECE_CODING
    if (coding === 0) {
      // A binary message's owner receives the whole buffer, without the header.
      return new Uint8Array(body)
    }
    if ((flags & BINARY_FLAG) !== 0 || body.length <= 2) {
      return null
    }
    const size = new DataView(body.buffer, body.byteOffset, body.byteLength).getUint16(0)
    if (size > LANE_PIECE_BYTES || size <= body.length) {
      return null
    }
    const dictionary = coding === DEFLATE_NEXT ? this.dictionary : undefined
    if (coding === DEFLATE_NEXT && !dictionary) {
      return null
    }
    // inflateSync truncates to its output buffer. Keep room for one byte
    // more so a stream longer than promised never passes the size check.
    const out = new Uint8Array(size + 1)
    try {
      const decoded = inflateSync(body.subarray(2), { out, dictionary })
      if (decoded.length !== size) {
        return null
      }
    } catch {
      return null
    }
    const piece = out.subarray(0, size)
    if (coding !== DEFLATE) {
      this.dictionary = piece
    }
    return piece
  }
}
