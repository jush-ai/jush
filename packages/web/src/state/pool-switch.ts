import { ref } from 'vue'
import { defineStore } from 'pinia'
import { reportError } from '@jush-agent/web-ui/infra/errors'
import { t as sidebarText } from '@jush-agent/web-ui/sidebar/locales/text'
import type { WorkflowChoice } from '@jush-agent/web-ui/agent/workflow-menu'
import type { PoolSwitchDialogMode } from '@jush-agent/web-ui/sidebar/PoolSwitchDialog.vue'
import { useResources } from './resources'

export interface PoolSwitchRequest {
  mode: PoolSwitchDialogMode
  projectId: string
  projectName: string
  currentWorkflowName?: string
  targetWorkflowId: string | null
  targetWorkflowName?: string
  runningSubagentCount?: number
  runningPoolCount?: number
  /** When leaving pool mode from a conversation's Workflow menu. */
  initiating?: {
    conversationId: string
    choice: WorkflowChoice
    label: string
    /** True when the initiating conversation already has a server record. */
    synced: boolean
  }
  /** Optional local callback run after the transition succeeds (e.g. updating a draft). */
  onApplied?: () => void
}

/**
 * Coordinates the single confirmation dialog for project Worker Pool transitions
 * triggered from any conversation's Workflow menu or the sidebar's Pool folder.
 */
export const usePoolSwitch = defineStore('pool-switch', () => {
  const resources = useResources()
  const request = ref<PoolSwitchRequest | null>(null)
  const busy = ref(false)

  function open(next: PoolSwitchRequest): void {
    if (busy.value) return
    request.value = next
  }

  function close(): void {
    if (busy.value) return
    request.value = null
  }

  async function confirm(): Promise<void> {
    const current = request.value
    if (!current || busy.value) return
    busy.value = true
    try {
      const initiating =
        current.mode === 'leave' && current.initiating?.synced
          ? {
              conversationId: current.initiating.conversationId,
              choice: current.initiating.choice,
            }
          : null
      await resources.setProjectPool(current.projectId, current.targetWorkflowId, initiating)
      current.onApplied?.()
      request.value = null
    } catch (error) {
      reportError(sidebarText('refused.poolSwitch'), error, {
        site: 'refused.poolSwitch',
        userVisible: true,
      })
    } finally {
      busy.value = false
    }
  }

  return {
    request,
    busy,
    open,
    close,
    confirm,
  }
})
