import { z } from 'zod'
import type { Block } from '@jush-agent/protocol'
import { baseName, parentPath, relativePath } from '../files/paths'
import { t } from './locales/text'

/**
 * What each context source told the page of its newest block, by the source:
 * each in the source's own form, which what shows it reads.
 */
export type ContextFacts = Readonly<Record<string, unknown>>

/** The plugin whose blocks hold the user's and the project's instructions. */
export const INSTRUCTIONS = 'instructions'
/** The source whose blocks hold the text of the conversation's workflow. */
export const WORKFLOWS = 'workflows'

/** One text the model holds as instructions, which the context card lists. */
const instructionEntrySchema = z.discriminatedUnion('kind', [
  z.object({ kind: z.literal('personal') }),
  z.object({ kind: z.literal('file'), path: z.string() }),
  z.object({ kind: z.literal('workflow'), name: z.string(), path: z.string() }),
])
export type InstructionEntry = z.infer<typeof instructionEntrySchema>

/** What an instructions block tells: the parts of its text, in its order. */
const instructionsFactsSchema = z.object({ entries: z.array(instructionEntrySchema) })
/** What a workflow's block tells of it. */
const workflowFactsSchema = z.object({ name: z.string(), path: z.string() })

/**
 * The facts of the newest block of `source` in `blocks`, none when that
 * block has none; without such a block, those `before` holds, which a page of
 * the transcript named for a block the page does not hold.
 */
function newestFacts(source: string, blocks: readonly Block[], before: ContextFacts): unknown {
  for (let index = blocks.length - 1; index >= 0; index -= 1) {
    const block = blocks[index]
    if (block.type === 'context' && block.source === source) {
      return block.facts
    }
  }
  return before[source]
}

/**
 * What the model holds of the user's and the project's instructions, in the
 * order of their block, and then the conversation's workflow.
 */
export function loadedInstructions(blocks: readonly Block[], before: ContextFacts = {}): readonly InstructionEntry[] {
  const instructions = instructionsFactsSchema.safeParse(newestFacts(INSTRUCTIONS, blocks, before))
  const workflow = workflowFactsSchema.safeParse(newestFacts(WORKFLOWS, blocks, before))
  return [
    ...(instructions.data?.entries ?? []),
    ...(workflow.success ? [{ kind: 'workflow' as const, ...workflow.data }] : []),
  ]
}

/** One row of the context card's Instructions. */
export interface InstructionRow {
  entry: InstructionEntry
  /**
   * What the row says:
   *
   * - `Personal instructions`
   * - a project file's path from the outermost file's directory
   * - `Workflow: Review Team` for the conversation's workflow
   */
  label: string
  /**
   * The full path of a file, the workflow's included; none for the personal
   * instructions.
   */
  path: string | null
}

/**
 * The rows for `entries`, each project file named from the directory of
 * the outermost one, as `AGENTS.md` and `web/CLAUDE.md`, and the workflow
 * by its name.
 */
export function instructionRows(entries: readonly InstructionEntry[]): InstructionRow[] {
  let base: string | null = null
  for (const entry of entries) {
    if (entry.kind === 'file') {
      base = parentPath(entry.path)
      break
    }
  }
  return entries.map((entry) => {
    switch (entry.kind) {
      case 'personal':
        return { entry, label: t('context.personalInstructions'), path: null }
      case 'workflow':
        return { entry, label: t('context.workflowInstructions', { name: entry.name }), path: entry.path }
      case 'file': {
        const label = base === null ? baseName(entry.path) : relativePath(base, entry.path)
        return { entry, label, path: entry.path }
      }
    }
  })
}
