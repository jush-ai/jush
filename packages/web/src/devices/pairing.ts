import { computed, type ComputedRef } from 'vue'
import type { PairingClaimOptions, PairingResult } from '@jush-agent/web-ui/devices/pairing'
import { ApiError, apiRequest, jsonBody, readResponse } from '../api/client'
import { listedDeviceAnswerSchema, type Claim, type InstallCommands } from '@jush-agent/protocol'
import { useProduct } from '../state/product'

/** The refusals of a pairing code the dialog words itself. */
const PAIRING_REFUSALS = ['invalid_code', 'rate_limited'] as const

/** The install commands the product state carries; null until it has loaded. */
export function useInstallCommands(): ComputedRef<InstallCommands | null> {
  const product = useProduct()
  return computed(() => product.snapshot?.installCommands ?? null)
}

export async function claimDevice(
  code: string,
  options?: PairingClaimOptions,
): Promise<PairingResult> {
  try {
    const body: Claim = {
      code,
      ...(options?.replace ? { replace: options.replace } : {}),
      ...(options?.restricted ? { restricted: true } : {}),
    }
    const response = await apiRequest('/devices/claim', {
      method: 'POST',
      signal: options?.signal,
      ...jsonBody(body),
    })
    // The device list shows it once the channel brings the devices.
    const { device } = await readResponse(response, listedDeviceAnswerSchema)
    return {
      ok: true,
      device: { id: device.id, name: device.name },
    }
  } catch (error) {
    if (error instanceof ApiError) {
      if (error.code === 'device_not_found' || error.code === 'device_managed') {
        return { ok: false, code: 'device_unavailable', requestId: error.requestId }
      }
      const refusal = PAIRING_REFUSALS.find((candidate) => candidate === error.code)
      if (refusal !== undefined) {
        return { ok: false, code: refusal, requestId: error.requestId }
      }
    }
    throw error
  }
}
