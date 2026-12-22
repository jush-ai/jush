import { computed } from 'vue'
import { defineStore } from 'pinia'
import { reportError } from '@jush-agent/web-ui/infra/errors'
import { PluginCallError } from '@jush-agent/web-ui/plugins/page'
import type { CredentialReveal, MessageCredentials } from '@jush-agent/web-ui/markdown/types'
import type { SettingsCredential, SettingsCredentialDraft, SettingsCredentialPatch } from '@jush-agent/web-ui/settings/types'
import {
  PLUGIN,
  credentialsReasonSchema,
  credentialsStateSchema,
  revealedValueSchema,
  savedCredentialSchema,
  type CredentialsReason,
  type NewCredential,
  type RemoveCredential,
  type RevealField,
  type SavedCredential,
  type UpdateCredential,
} from '@jush-agent/plugin-credentials'
import type { DeviceScope } from '@jush-agent/web-ui/plugins/page'
import { confirmationHost } from '../auth/handoff'
import { callPlugin } from '../plugins/host'
import { useResources } from '../state/resources'
import { useProduct, type Answer } from '../state/product'
import { t } from './locales/text'

/** The catalogue's code for each reason the credentials plugin refuses a call for, which says it in the page's words. */
const REASON_CODES: Record<CredentialsReason, string> = {
  not_found: 'credential_not_found',
  name_taken: 'credential_name_taken',
  request_not_found: 'credential_request_not_found',
  value_missing: 'invalid_answer',
  unknown_field: 'invalid_answer',
  fields_differ: 'credential_fields_differ',
}

/** A refusal of the credentials plugin under the catalogue's code for its reason, which `errorMessage` words. */
class CredentialsRefusal extends Error {
  constructor(
    readonly code: string,
    message: string,
    readonly requestId: string | null,
  ) {
    super(message)
    this.name = 'CredentialsRefusal'
  }
}

/**
 * Calls the credentials plugin's method `method`, the user's or of a
 * conversation; a refusal is thrown under the catalogue's code for its
 * reason, any other failure as a page sees it.
 */
export async function callCredentials(method: string, params: object, on: DeviceScope | null = null): Promise<unknown> {
  try {
    return await callPlugin(PLUGIN, method, params, on)
  } catch (error) {
    const reason = error instanceof PluginCallError ? credentialsReasonSchema.safeParse(error.reason) : null
    if (error instanceof PluginCallError && reason?.success) {
      throw new CredentialsRefusal(REASON_CODES[reason.data], error.message, error.requestId)
    }
    throw error
  }
}

/** The credentials in name order, as the plugin lists them: `credential` in its place by id. */
function withCredential(credentials: SavedCredential[], credential: SavedCredential): SavedCredential[] {
  const others = credentials.filter((candidate) => candidate.id !== credential.id)
  return [...others, credential].sort((a, b) => a.name.localeCompare(b.name))
}

/** The user's credentials as the product state holds the plugin's user state; none before it is read. */
function savedOf(state: unknown): SavedCredential[] {
  const read = credentialsStateSchema.safeParse(state)
  return read.success ? read.data.credentials : []
}

/** The answer that leaves the credentials as `next` makes them of those the page last read. */
function credentialsAnswer(next: (current: SavedCredential[]) => SavedCredential[]): Answer {
  return (read) => ({ type: 'plugin', plugin: PLUGIN, state: { credentials: next(savedOf(read.pluginStates?.[PLUGIN])) } })
}

/**
 * The user's credentials as Settings › Credentials changes them: the
 * credentials plugin's user state, which the product state carries, each
 * visible field with its value and never a secret one's, which a reply's
 * card asks for alone (`messageCredentials`). A created, changed or deleted
 * credential shows its answer, and the synchronization channel's `plugin`
 * part brings the same to every other page.
 */
const useCredentialStore = defineStore('credential-settings', () => {
  const product = useProduct()
  const credentials = computed<SettingsCredential[]>(() =>
    savedOf(product.snapshot?.pluginStates?.[PLUGIN]).map((credential) => ({
      id: credential.id,
      name: credential.name,
      note: credential.note,
      fields: credential.fields.map(({ value, ...field }) => ({ ...field, value: value ?? null })),
      keepUntil: credential.keepUntil,
      lastUsedAt: credential.lastUsedAt,
      createdAt: credential.createdAt,
    })),
  )
  /** Whether the credentials were read, which the product state brings. */
  const load = computed<'loading' | 'ready'>(() => (product.snapshot?.pluginStates?.[PLUGIN] === undefined ? 'loading' : 'ready'))

  /** Creates a credential with no values yet, kept always as one the user adds is, and answers its id. */
  async function createCredential(draft: SettingsCredentialDraft): Promise<string> {
    const at = product.sent()
    const params: NewCredential = {
      name: draft.name,
      keep: 'always',
      fields: draft.fields.map((field) => ({ ...field, value: '' })),
    }
    const credential = savedCredentialSchema.parse(await callCredentials('create', params))
    product.answered(at, credentialsAnswer((current) => withCredential(current, credential)))
    return credential.id
  }

  /** Changes a credential; a refusal is thrown, in words for the user. */
  async function changeCredential(id: string, patch: SettingsCredentialPatch): Promise<void> {
    const at = product.sent()
    const params: UpdateCredential = { id, patch }
    const credential = savedCredentialSchema.parse(await callCredentials('update', params))
    product.answered(at, credentialsAnswer((current) => withCredential(current, credential)))
  }

  async function deleteCredential(id: string): Promise<void> {
    const at = product.sent()
    const params: RemoveCredential = { id }
    await callCredentials('remove', params)
    product.answered(at, credentialsAnswer((current) => current.filter((credential) => credential.id !== id)))
  }

  return { credentials, load, createCredential, changeCredential, deleteCredential }
})

/**
 * The user's credentials as the cards of their replies read them: the list
 * Settings shows, and a secret field's value, which the plugin's `reveal`
 * answers a session verified in the last five minutes. A name is found as
 * the plugin finds it, whatever its case.
 */
export function messageCredentials(): MessageCredentials {
  const store = useCredentialStore()
  const resources = useResources()
  return {
    find(name) {
      if (store.load === 'loading')
        return { state: 'loading' }
      const wanted = name.toLowerCase()
      const found = store.credentials.find((credential) => credential.name.toLowerCase() === wanted)
      return found ? { state: 'found', credential: found } : { state: 'missing' }
    },
    async reveal(id, field): Promise<CredentialReveal> {
      try {
        const params: RevealField = { id, field }
        const { value } = revealedValueSchema.parse(await callCredentials('reveal', params))
        return { kind: 'revealed', value }
      } catch (error) {
        if (error instanceof PluginCallError && error.reason === 'verification_required')
          return { kind: 'needsVerification' }
        reportError(t('credentials.revealFailed'), error, { site: 'credentials.revealFailed', userVisible: true })
        return { kind: 'failed' }
      }
    },
    get verification() {
      return confirmationHost()
    },
    get email() {
      return resources.email
    },
  }
}

/** The credential settings. */
export function useCredentialSettings(): ReturnType<typeof useCredentialStore> {
  return useCredentialStore()
}
