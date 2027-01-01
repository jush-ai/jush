import { UPLOAD_CHUNK_BYTES } from '@jush-ai/protocol'

/** Size of each slice read while streaming SHA-256 on large files (4 MiB). */
const HASH_SLICE_BYTES = 4 * 1024 * 1024

// FIPS 180-4 round constants.
const K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
])

/** Incremental FIPS 180-4 SHA-256 hasher for files too large to buffer whole. */
class IncrementalSha256 {
  private readonly h = new Uint32Array([
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
    0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
  ])
  private readonly buf = new Uint8Array(64)
  private readonly w = new Uint32Array(64)
  private bufLen = 0
  private totalBytes = 0

  private compress(block: Uint8Array, offset: number): void {
    const w = this.w
    const h = this.h
    for (let i = 0; i < 16; i += 1) {
      const j = offset + i * 4
      w[i] = ((block[j]! << 24) | (block[j + 1]! << 16) | (block[j + 2]! << 8) | block[j + 3]!) >>> 0
    }
    for (let i = 16; i < 64; i += 1) {
      const w15 = w[i - 15]!
      const w2 = w[i - 2]!
      const s0 = ((w15 >>> 7) | (w15 << 25)) ^ ((w15 >>> 18) | (w15 << 14)) ^ (w15 >>> 3)
      const s1 = ((w2 >>> 17) | (w2 << 15)) ^ ((w2 >>> 19) | (w2 << 13)) ^ (w2 >>> 10)
      w[i] = (w[i - 16]! + s0 + w[i - 7]! + s1) >>> 0
    }
    let a = h[0]!
    let b = h[1]!
    let c = h[2]!
    let d = h[3]!
    let e = h[4]!
    let f = h[5]!
    let g = h[6]!
    let h0 = h[7]!
    for (let i = 0; i < 64; i += 1) {
      const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7))
      const ch = (e & f) ^ (~e & g)
      const t1 = (h0 + S1 + ch + K[i]! + w[i]!) >>> 0
      const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10))
      const maj = (a & b) ^ (a & c) ^ (b & c)
      const t2 = (S0 + maj) >>> 0
      h0 = g
      g = f
      f = e
      e = (d + t1) >>> 0
      d = c
      c = b
      b = a
      a = (t1 + t2) >>> 0
    }
    h[0] = (h[0]! + a) >>> 0
    h[1] = (h[1]! + b) >>> 0
    h[2] = (h[2]! + c) >>> 0
    h[3] = (h[3]! + d) >>> 0
    h[4] = (h[4]! + e) >>> 0
    h[5] = (h[5]! + f) >>> 0
    h[6] = (h[6]! + g) >>> 0
    h[7] = (h[7]! + h0) >>> 0
  }

  update(chunk: Uint8Array): void {
    this.totalBytes += chunk.length
    let offset = 0
    if (this.bufLen > 0) {
      const take = Math.min(64 - this.bufLen, chunk.length)
      this.buf.set(chunk.subarray(0, take), this.bufLen)
      this.bufLen += take
      offset += take
      if (this.bufLen === 64) {
        this.compress(this.buf, 0)
        this.bufLen = 0
      }
    }
    while (offset + 64 <= chunk.length) {
      this.compress(chunk, offset)
      offset += 64
    }
    if (offset < chunk.length) {
      this.buf.set(chunk.subarray(offset), 0)
      this.bufLen = chunk.length - offset
    }
  }

  hex(): string {
    const bits = BigInt(this.totalBytes) * 8n
    this.buf[this.bufLen++] = 0x80
    if (this.bufLen > 56) {
      this.buf.fill(0, this.bufLen)
      this.compress(this.buf, 0)
      this.bufLen = 0
    }
    this.buf.fill(0, this.bufLen, 56)
    new DataView(this.buf.buffer).setBigUint64(56, bits, false)
    this.compress(this.buf, 0)
    let out = ''
    for (let i = 0; i < 8; i += 1) {
      out += this.h[i]!.toString(16).padStart(8, '0')
    }
    return out
  }
}

/** The same buffer can be sent after hashing, without reading the file again. */
export async function hashBytes(bytes: ArrayBuffer): Promise<string> {
  if (globalThis.crypto?.subtle)
    return new Uint8Array(await crypto.subtle.digest('SHA-256', bytes)).toHex()
  const hash = new IncrementalSha256()
  hash.update(new Uint8Array(bytes))
  return hash.hex()
}

/**
 * Computes the lowercase hexadecimal SHA-256 of `file`. Files up to one upload
 * chunk use native Web Crypto; larger files stream in 4 MiB slices so browser
 * memory stays bounded, calling `options.progress` with a `0..1` fraction after
 * each slice.
 */
export async function hashFileSha256(
  file: File,
  options?: { signal?: AbortSignal; progress?: (fraction: number) => void },
): Promise<string> {
  const signal = options?.signal
  if (signal?.aborted) {
    throw signal.reason
  }
  if (file.size <= UPLOAD_CHUNK_BYTES) {
    const digest = await hashBytes(await file.arrayBuffer())
    options?.progress?.(1)
    return digest
  }
  const hasher = new IncrementalSha256()
  for (let offset = 0; offset < file.size; offset += HASH_SLICE_BYTES) {
    if (signal?.aborted) {
      throw signal.reason
    }
    const end = Math.min(offset + HASH_SLICE_BYTES, file.size)
    const buffer = await file.slice(offset, end).arrayBuffer()
    hasher.update(new Uint8Array(buffer))
    options?.progress?.(file.size ? end / file.size : 1)
  }
  return hasher.hex()
}
