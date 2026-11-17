<script setup lang="ts">
import { computed, ref, shallowRef, watch } from 'vue'
import { useIntervalFn } from '@vueuse/core'
import { errorMessage } from '@jush-agent/web-ui/infra/errors'
import SettingsUsage from '@jush-agent/web-ui/settings/SettingsUsage.vue'
import { useUsageSpan, useUsageSplit, type UsageReport, type UsageSplit } from '@jush-agent/web-ui/settings/usage'
import { holdsNow, periodEdges, periodOf, type UsagePeriod } from '@jush-agent/web-ui/settings/usage-period'
import { apiRequest, readResponse } from '../api/client'
import { usageReportSchema } from '@jush-agent/protocol'
import { useProduct } from '../state/product'

/**
 * Settings › Usage (`crates/backend-http/src/usage.rs`): the report of the
 * period and split shown, read when either changes, and once a minute while
 * the period is the current one. The span and the split are kept by the
 * browser; the period opens on the current one.
 */
const product = useProduct()
const span = useUsageSpan()
const chosenSplit = useUsageSplit()

/** How often the current period is read again, as the context card reads its last hour. */
const REFRESH_MS = 60_000

const now = ref(new Date())
const period = ref<UsagePeriod>(periodOf(span.value, now.value))
watch(period, (shown) => { span.value = shown.span })

/** Every user's usage is an administrator's view, on an instance whose providers the master shares. */
const splits = computed<UsageSplit[]>(() =>
  product.snapshot?.mode === 'shared' && product.snapshot.user && product.snapshot.user.role !== 'user'
    ? ['account', 'model', 'user']
    : ['account', 'model'])
const split = computed<UsageSplit>({
  get: () => (splits.value.includes(chosenSplit.value) ? chosenSplit.value : 'account'),
  set: (value) => { chosenSplit.value = value },
})

const report = shallowRef<UsageReport | null>(null)
const load = ref<'loading' | 'ready' | 'failed'>('loading')
const failure = ref<string | null>(null)

/** The read whose answer the section shows; an earlier one's is dropped. */
let reading: AbortController | null = null

async function read(): Promise<void> {
  reading?.abort()
  const controller = new AbortController()
  reading = controller
  load.value = 'loading'
  const edges = periodEdges(period.value).map((edge) => edge.getTime()).join(',')
  try {
    const answer = await readResponse(
      await apiRequest(`/usage?edges=${edges}&split=${split.value}`, { signal: controller.signal }),
      usageReportSchema,
    )
    if (reading !== controller) return
    report.value = answer
    load.value = 'ready'
  } catch (error) {
    if (reading !== controller) return
    failure.value = errorMessage(error)
    load.value = 'failed'
  }
}
watch([period, split], read, { immediate: true })

useIntervalFn(() => {
  now.value = new Date()
  if (holdsNow(period.value, now.value) && load.value !== 'loading')
    void read()
}, REFRESH_MS)
</script>

<template>
  <SettingsUsage
    v-model:period="period"
    v-model:split="split"
    :report="report"
    :load="load"
    :error="failure"
    :splits="splits"
    :now="now"
    @retry="read"
  />
</template>
