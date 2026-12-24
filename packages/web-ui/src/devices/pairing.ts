import { t } from './locales/text'
import { requestIdOf, type ShownError } from '../infra/errors'
import { onScopeDispose, ref } from 'vue'

export type PairingDevice = {
  id: string
  name: string
}
export type PairingClaimOptions = {
  /** Replace this paired device in place instead of creating a new one. */
  replace?: string
  /** Pair as a restricted device (attach-only, no account RPCs). */
  restricted?: boolean
  signal?: AbortSignal
}
export type PairingReplaceTarget = {
  id: string
  name: string
  /** Whether the replaced device is already restricted (replacement stays restricted). */
  restricted?: boolean
}
export type PairingResult =
  | {
      ok: true
      device: PairingDevice
    }
  | {
      ok: false
      code: 'invalid_code' | 'rate_limited' | 'device_unavailable' | 'unavailable'
      /** The request that refused the code; none when no answer came. */
      requestId: string | null
    }
export type PairingPhase =
  | { kind: 'setup' }
  | {
      kind: 'code'
      error?: ShownError
    }
  | { kind: 'pairing' }
  | {
      kind: 'done'
      device: PairingDevice
    }

export const pairingErrors = {
  get invalid_code() {
    return t('pairing.invalidCode')
  },
  get rate_limited() {
    return t('pairing.rateLimited')
  },
  get device_unavailable() {
    return t('pairing.deviceUnavailable')
  },
  get unavailable() {
    return t('pairing.unavailable')
  },
}

/** UI lifecycle shared by settings, onboarding and device-selection entry points. */
export function useDevicePairing(
  claim: (code: string, options?: PairingClaimOptions) => Promise<PairingResult>,
) {
  const isOpen = ref(false)
  const phase = ref<PairingPhase>({ kind: 'setup' })
  const replacing = ref<PairingReplaceTarget | null>(null)
  let controller: AbortController | null = null
  function cancelRequest() {
    controller?.abort()
    controller = null
  }
  let generation = 0
  /** Hears of the device this opening pairs: the device menu it was started beside, if any. */
  let onPaired: ((device: PairingDevice) => void) | null = null
  function reset(next: PairingPhase = { kind: 'setup' }) {
    cancelRequest()
    generation++
    phase.value = next
  }
  function close() {
    cancelRequest()
    generation++
    onPaired = null
    isOpen.value = false
  }
  /** Opens on its first step to add a device; `paired` hears of it once the claim succeeds. */
  function open(paired?: (device: PairingDevice) => void) {
    cancelRequest()
    generation++
    replacing.value = null
    onPaired = paired ?? null
    phase.value = { kind: 'setup' }
    isOpen.value = true
  }
  /** Opens on its first step to replace `target` in place. */
  function openReplace(target: PairingReplaceTarget, paired?: (device: PairingDevice) => void) {
    cancelRequest()
    generation++
    replacing.value = target
    onPaired = paired ?? null
    phase.value = { kind: 'setup' }
    isOpen.value = true
  }
  async function submit(code: string, restricted = false) {
    if (phase.value.kind !== 'code' || !code.trim()) {
      return
    }
    const request = ++generation
    phase.value = { kind: 'pairing' }
    let result: PairingResult
    try {
      controller = new AbortController()
      result = await claim(code.trim(), {
        replace: replacing.value?.id,
        restricted: Boolean(replacing.value?.restricted || restricted),
        signal: controller.signal,
      })
    } catch (error) {
      result = {
        ok: false,
        code: 'unavailable',
        requestId: requestIdOf(error),
      }
    }
    if (request !== generation) {
      return
    }
    if (!result.ok) {
      phase.value = {
        kind: 'code',
        // A code the user mistyped is theirs to correct: it names no request.
        error: { message: pairingErrors[result.code], requestId: result.code === 'invalid_code' ? null : result.requestId },
      }
      return
    }
    phase.value = {
      kind: 'done',
      device: result.device,
    }
    onPaired?.(result.device)
  }
  // Disposed with the component that opened it, or with any effect scope.
  onScopeDispose(close)
  return {
    isOpen,
    phase,
    replacing,
    open,
    openReplace,
    close,
    reset,
    submit,
  }
}
