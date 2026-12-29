// A recording's loudness and duration, shared by every player showing it.
// Only media without a server preview need the browser's decoder. A failed
// network read never starts a download of the recording.

import { audioWaveformSchema, WAVEFORM_BARS, type AudioWaveform } from '@jush-agent/protocol'
import { readPreview } from '../agent/media-source'

interface Reading {
  result: Promise<AudioWaveform | null>
  stop: AbortController
  /** How many players wait for it. */
  waiting: number
}

/** Readings by preview address, or by the local file's address. */
const readings = new Map<string, Reading>()

/**
 * Equal intervals of the file, smoothed with their neighbors and scaled so
 * the loudest is 1. A player that leaves while waiting gives up its share.
 */
export function waveformOf(src: string, preview: string | undefined, signal: AbortSignal): Promise<AudioWaveform | null> {
  const key = preview ?? src
  let reading = readings.get(key)
  if (!reading) {
    const stop = new AbortController()
    const result = readWaveform(src, preview, stop.signal).then((read) => read ? { seconds: read.seconds, levels: smoothLevels(read.levels) } : null, () => null)
    reading = { result, stop, waiting: 0 }
    const started = reading
    void result.then((read) => {
      if (read === null && readings.get(key) === started)
        readings.delete(key)
    })
    readings.set(key, reading)
  }
  const mine = reading
  mine.waiting += 1
  signal.addEventListener('abort', () => {
    mine.waiting -= 1
    if (mine.waiting === 0 && !mine.stop.signal.aborted) {
      mine.stop.abort()
      if (readings.get(key) === mine)
        readings.delete(key)
    }
  }, { once: true })
  return Promise.race([mine.result, new Promise<null>((resolve) => signal.addEventListener('abort', () => resolve(null), { once: true }))])
}

async function readWaveform(src: string, preview: string | undefined, signal: AbortSignal): Promise<AudioWaveform | null> {
  const waveform = await readPreview(preview, signal)
  // A server from before previews can ignore the query and return audio.
  // Decode those bytes as they stand rather than downloading them again.
  if (waveform && !waveform.headers.get('content-type')?.startsWith('audio/'))
    return audioWaveformSchema.parse(await waveform.json())
  const response = waveform ?? await fetch(src, { signal })
  if (!response.ok)
    return null
  const bytes = await response.arrayBuffer()
  if (signal.aborted)
    return null
  const context = new AudioContext()
  try {
    const audio = await context.decodeAudioData(bytes)
    const channels = Array.from({ length: audio.numberOfChannels }, (_, channel) => audio.getChannelData(channel))
    return { seconds: audio.duration, levels: loudness(channels, WAVEFORM_BARS) }
  } finally {
    void context.close()
  }
}

function loudness(channels: Float32Array[], count: number): number[] {
  const length = channels[0]?.length ?? 0
  const span = Math.max(1, Math.floor(length / count))
  return Array.from({ length: count }, (_, i) => {
    let sum = 0
    const end = Math.min(length, (i + 1) * span)
    for (const samples of channels) {
      for (let at = i * span; at < end; at++)
        sum += samples[at]! * samples[at]!
    }
    return Math.sqrt(sum / (span * channels.length))
  })
}

function smoothLevels(levels: number[]): number[] {
  const smooth = levels.map((level, i) => (levels[Math.max(0, i - 1)]! + 2 * level + levels[Math.min(levels.length - 1, i + 1)]!) / 4)
  const loudest = Math.max(...smooth) || 1
  // A gentle curve, so quiet speech still shows and pauses read as pauses.
  return smooth.map((level) => (level / loudest) ** 1.2)
}
