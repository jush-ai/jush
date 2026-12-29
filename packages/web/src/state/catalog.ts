import type { ModelInfo } from '@jush-agent/web-ui/transport/protocol'
import type {
  SettingsAccountPlace,
  SettingsProviderEntry,
  SettingsProviderModel,
  SettingsWireApi,
} from '@jush-agent/web-ui/settings/types'
import { providerLogo } from '@jush-agent/web-ui/settings/vendor-logos'
import { onImages } from '@jush-agent/web-ui/settings/window-name'
import {
  appliedContextLimit,
  type AuthState,
  type QuotaSnapshot,
  type RuntimeState,
  type WireApi,
  type AccountDto,
  type AccountMachineDto,
  type CatalogModel,
  type CatalogProvider,
  type ProviderState,
} from '@jush-agent/protocol'

/**
 * The name of the CLI that `providerId`'s requests start on the Subscriptions
 * machine, by the catalog; null when its requests are HTTP or the catalog
 * lacks it.
 */
export function cliNameOf(catalog: readonly CatalogProvider[], providerId: string): string | null {
  return catalog.find((provider) => provider.providerId === providerId)?.cliName ?? null
}

export interface ProductProvider extends SettingsProviderEntry {
  providerType: string
  /** The name of the CLI its requests start on the Subscriptions machine; null when they are HTTP. */
  cliName: string | null
  configured: boolean
  keyConfigured: boolean
}

/**
 * Each protocol as the backend names it: the family that speaks it, and the
 * wire of a family that has more than one.
 */
export const PROTOCOLS: Readonly<Record<SettingsWireApi, { providerType: string; wireApi?: WireApi }>> = {
  'anthropic-messages': { providerType: 'anthropic' },
  'google-generative': { providerType: 'google' },
  'openai-chat': { providerType: 'openai', wireApi: 'chat-completions' },
  'openai-responses': { providerType: 'openai', wireApi: 'responses' },
}

/** The protocol of an entry of family `providerType` on `wire`: an OpenAI wire's for a family not listed. */
export function wireApi(providerType: string, wire: WireApi | null | undefined): SettingsWireApi {
  const spoken = (Object.keys(PROTOCOLS) as SettingsWireApi[]).find((name) => {
    const protocol = PROTOCOLS[name]
    return protocol.providerType === providerType && (protocol.wireApi === undefined || protocol.wireApi === (wire ?? 'responses'))
  })
  return spoken ?? (wire === 'chat-completions' ? 'openai-chat' : 'openai-responses')
}

/** A catalog model as the composer takes it, with `limit`, the context limit the user stored on it. */
export function modelInfo(model: CatalogModel, limit: number | null): ModelInfo {
  const metadata = model.selection.model
  return {
    id: model.id,
    name: model.displayName,
    contextWindow: model.contextWindow,
    contextLimit: appliedContextLimit(model.contextWindow, limit),
    acceptedExtensions: metadata.acceptedExtensions,
    reasoning: model.supportedThinkingEfforts?.length
      ? {
          efforts: model.supportedThinkingEfforts,
          canDisable: model.canDisableThinking !== false,
        }
      : null,
    serviceTiers: model.serviceTiers.map((tier) => ({ id: tier.id, label: tier.label, fast: tier.fast })),
  }
}

/** A catalog model as Settings › Providers lists it; `enabled` is whether the user has it on. */
export function settingsModel(
  model: CatalogModel,
  enabled: boolean,
): SettingsProviderModel {
  return {
    id: model.id,
    name: model.displayName,
    contextWindow: model.contextWindow,
    outputLimit: model.outputLimit,
    efforts: model.supportedThinkingEfforts ?? [],
    extensions:
      model.selection.model.acceptedExtensions?.map(
        (extension) => `.${extension}`,
      ) ?? null,
    fastTier: model.serviceTiers.find((tier) => tier.fast)?.id ?? null,
    thinkingForm: model.thinkingForm,
    interleavedThinking: model.interleavedThinking,
    enabled,
  }
}

/** Which entries and models the user turned off, as the preferences say. */
export interface Hidden {
  provider(providerId: string): boolean
  model(providerId: string, modelId: string): boolean
}

/**
 * When `snapshot` last read the account's own windows: the start of the
 * latest request that reported one, so an image's answer, which reports
 * only image windows, leaves it; when the snapshot was observed for one
 * stored before windows kept the time (`QuotaSnapshot::read_at`).
 */
function ownWindowsReadAt(snapshot: QuotaSnapshot): string {
  const reads = snapshot.windows
    .filter((window) => !onImages(window))
    .flatMap((window) => (window.requestedAt ? [window.requestedAt] : []))
  return reads.reduce((latest, read) => (Date.parse(read) > Date.parse(latest) ? read : latest), reads[0] ?? snapshot.observedAt)
}

/**
 * Why an incomplete entry cannot infer yet, from its catalog's availability
 * (`crates/core/src/provider_settings.rs`); null once it has
 * everything it needs to try.
 */
export function setupOf(catalog: CatalogProvider | undefined): { message: string } | null {
  const availability = catalog?.availability
  return availability?.type === 'unavailable' && availability.reason === 'setup'
    ? { message: availability.message }
    : null
}

/** What a provider's health says in words, when it says anything. */
function healthMessage(health: AuthState | RuntimeState): string | undefined {
  return 'message' in health ? health.message : undefined
}

/** The family of a provider another Jush server shares (`crates/provider-relay`). */
const RELAY = 'relay'

/**
 * The plan an account is on (`packages/web-ui/src/ui/dates.ts`): what its
 * quota snapshot reports; empty before one, or when it names none.
 */
export function accountPlan(account: Pick<AccountDto, 'quota'>): string {
  return account.quota?.plan?.label || account.quota?.plan?.id || ''
}

/**
 * Where an account's CLI runs: on one of the `machines` of accounts' own, or
 * on the Subscriptions machine, which connects through the server; null for
 * an account whose family runs none.
 */
function accountPlace(device: string | null, machines: readonly AccountMachineDto[]): SettingsAccountPlace | null {
  if (device === null) {
    return null
  }
  const own = machines.find((machine) => machine.id === device)
  return { through: own?.through ?? { kind: 'server' }, ownMachine: own !== undefined }
}

export function providerView(
  entry: ProviderState,
  catalog: CatalogProvider | undefined,
  hidden: Hidden,
  machines: readonly AccountMachineDto[],
): ProductProvider {
  const details = entry.details.type === 'read' ? entry.details : null
  const auth = details?.auth.status
  const runtime = details?.runtime.status
  const setup = setupOf(catalog)
  const state =
    setup
      ? 'setup'
      : !details || auth === 'error' || runtime === 'error'
      ? 'error'
      : auth === 'unauthenticated'
        ? 'signed-out'
        : runtime === 'unavailable'
          ? 'unreachable'
          : 'ready'
  return {
    id: entry.id,
    name: entry.label,
    kind: entry.kind,
    providerType: entry.providerType,
    configured: true,
    cliName: details?.cliName ?? catalog?.cliName ?? null,
    keyConfigured: entry.hasApiKey,
    vendorId: entry.vendorId,
    compatible: entry.compatible,
    // The `media` family's entries make media alone.
    makesText: entry.providerType !== 'media',
    baseUrl: entry.baseUrl ?? '',
    throughDevice: entry.throughDevice,
    ...(entry.kind === 'subscription'
      ? {
          connectsThrough: entry.connectsThrough,
          forbidsThirdParty: entry.forbidsThirdParty,
          keepsSessions: entry.keepsSessions,
        }
      : {}),
    // Another Jush's provider, by the host its share key names.
    ...(entry.providerType === RELAY ? { lender: entry.baseUrl ? new URL(entry.baseUrl).host : null } : {}),
    ...(entry.kind === 'api_key' ? { headers: entry.headers.map((header) => ({ ...header })) } : {}),
    wireApi: wireApi(entry.providerType, entry.wireApi),
    apiKey: '',
    cacheTtl: entry.cacheTtlPresets ? { value: entry.cacheTtl, presets: entry.cacheTtlPresets } : undefined,
    // A compatible API has no catalog: its list is the one the user keeps.
    modelSource: entry.models || entry.compatible ? 'manual' : 'catalog',
    // The Unix epoch is what a list that was never downloaded reports: no time to show.
    catalogFetched: catalog && Date.parse(catalog.sourceFetchedAt) > 0 ? catalog.sourceFetchedAt : null,
    state,
    // A healthy provider's messages are notes ("Uses the … API"), not failures;
    // an incomplete one says what it lacks on its fields.
    detail: state === 'ready' || state === 'setup'
      ? undefined
      : entry.details.type === 'failed'
        ? entry.details.message
        : healthMessage(entry.details.auth) ?? healthMessage(entry.details.runtime),
    enabled: !hidden.provider(entry.id),
    // The catalog lists the text models; a compatible API's models of other
    // kinds are its own list's, each only its ID and name, an audio model
    // with the kinds the catalog's audio models say it makes.
    models: [
      ...catalog?.models.map((model) =>
        settingsModel(model, !hidden.model(entry.id, model.id)),
      ) ?? [],
      ...(entry.models ?? []).flatMap((model) => model.kind && model.kind !== 'text'
        ? [{
            kind: model.kind,
            id: model.id,
            name: model.displayName,
            contextWindow: null,
            outputLimit: null,
            efforts: [],
            extensions: null,
            fastTier: null,
            enabled: true,
            ...(model.kind === 'audio'
              ? { kinds: catalog?.audioModels.find((listed) => listed.id === model.id)?.kinds ?? [] }
              : {}),
          }]
        : []),
    ],
    accounts:
      details?.accounts.map((account) => ({
        id: account.id,
        label: account.label,
        plan: accountPlan(account),
        active: account.id === details.active,
        signedOut: account.signedOut === true,
        quota: account.quota?.windows.flatMap((window) => {
          if (window.usedPercent === null) {
            return []
          }
          const name = { kind: window.kind, periodSeconds: window.periodSeconds ?? null, scope: window.scope }
          return [
            {
              id: window.id,
              name,
              used: window.usedPercent,
              max: 100,
              resetsAt: window.resetsAt,
              // Only an image's answer reports an image window, which a
              // refresh does not read: it shows when that answer came.
              ...(onImages(name) && window.requestedAt ? { readAt: window.requestedAt } : {}),
            },
          ]
        }) ?? [],
        quotaAt: account.quota ? ownWindowsReadAt(account.quota) : null,
        place: accountPlace(account.device, machines),
      })) ?? [],
    rotation: entry.kind === 'subscription' ? entry.rotation : undefined,
    // A vendor's media models are the catalog's; a compatible API's are its list's, above.
    media: {
      image: { ...entry.media.image, models: entry.compatible ? undefined : catalog?.imageModels ?? [] },
      video: { ...entry.media.video, models: entry.compatible ? undefined : catalog?.videoModels ?? [] },
      audio: { ...entry.media.audio, models: entry.compatible ? undefined : catalog?.audioModels ?? [] },
    },
    search: entry.search,
    cliSystemPrompt: entry.cliSystemPrompt,
    logo: providerLogo(entry),
  }
}
