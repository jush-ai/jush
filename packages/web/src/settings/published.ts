import { t } from './locales/text'
import { computed } from 'vue'
import { defineStore } from 'pinia'
import { reportError } from '@jush-ai/web-ui/infra/errors'
import type { PublishedVersion, SettingsPublication } from '@jush-ai/web-ui/settings/published'
import { apiRequest, jsonBody, readResponse } from '../api/client'
import {
  publicationAnswerSchema,
  publicationVersionsSchema,
  type PublicationDto,
  type PublicationRestore,
} from '../api/generated/web-api'
import { useHeldList, useProduct, type Answer } from '../state/product'

function publicationsAnswer(next: (current: PublicationDto[]) => PublicationDto[]): Answer {
  return (read) => ({ type: 'publications', publications: next(read.publications ?? []) })
}

/**
 * The user's publications as Settings › Published changes them: each change
 * shows its answer, and the `publications` part brings what an agent
 * publishes to every page.
 */
const usePublishedStore = defineStore('published-settings', () => {
  const product = useProduct()
  const publications = computed<SettingsPublication[]>(() => product.snapshot?.publications ?? [])

  function path(id: string, rest = ''): string {
    return `/publications/${encodeURIComponent(id)}${rest}`
  }

  async function readVersions(id: string): Promise<PublishedVersion[]> {
    return (await readResponse(await apiRequest(path(id, '/versions')), publicationVersionsSchema)).versions
  }

  /** Sends a change that answers the publication as it stands then. */
  async function change(id: string, route: string, body?: PublicationRestore): Promise<void> {
    const at = product.sent()
    const response = await apiRequest(path(id, route), { method: 'POST', ...(body && jsonBody(body)) })
    const { publication } = await readResponse(response, publicationAnswerSchema)
    product.answered(at, publicationsAnswer((current) => current.map((known) => (known.id === id ? publication : known))))
  }

  async function restore(id: string, version: number): Promise<void> {
    try {
      await change(id, '/restore', { version })
    } catch (error) {
      reportError(t('published.restoreFailed'), error, { site: 'published.restoreFailed', userVisible: true })
    }
  }

  async function reset(id: string): Promise<void> {
    try {
      await change(id, '/reset')
    } catch (error) {
      reportError(t('published.resetFailed'), error, { site: 'published.resetFailed', userVisible: true })
    }
  }

  async function remove(id: string): Promise<void> {
    const at = product.sent()
    try {
      await apiRequest(path(id), { method: 'DELETE' })
      product.answered(at, publicationsAnswer((current) => current.filter((known) => known.id !== id)))
    } catch (error) {
      reportError(t('published.removeFailed'), error, { site: 'published.removeFailed', userVisible: true })
    }
  }

  return { publications, readVersions, restore, reset, remove }
})

/** The publications' settings, which hold the user's publications while a view shows them. */
export function usePublishedSettings(): ReturnType<typeof usePublishedStore> {
  useHeldList('publications')
  return usePublishedStore()
}
