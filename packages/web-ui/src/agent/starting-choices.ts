import type { ModelSettings } from './model-selection'
import type { WorkflowChoice } from './workflow-menu'

/**
 * The choices made in one place, a project or outside projects, for its next
 * conversation. A project keeps them on itself, the conversations outside a
 * project in the preferences; what a new conversation starts with is the
 * backend's to say, in the state's `startingChoices`.
 */
export interface RememberedChoices {
  lastModel?: ModelSettings
  lastWorkflow?: WorkflowChoice
}
