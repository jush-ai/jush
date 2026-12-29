import { z } from 'zod'
import type { ReadCallChange } from '@jush-ai/web-ui/files/changes'
import type { ChangeReads, HistoryReads } from '@jush-ai/web-ui/files/kept-source'
import { ApiError, apiRequest, jsonBody, readSizedResponse } from '../api/client'
import { directRouteOn } from '../direct'
import { directBody, eitherPath } from '../direct/operations'
import { ChannelFailed } from '../direct/peer'
import { changeSidesSchema, gitBranchesSchema, gitCommitSchema, gitLogSchema, gitRepositoriesSchema, repositoriesRequestSchema, workingTreeChangesSchema, type GitFile, type GitQuery, type GitRepositories } from '../api/generated/web-api'
import { fileBrowserError, rawFileContents, readAtOf } from '../api/files'

/** A working tree on the primary device. Both paths use the same query
 * and answer schemas; only the relay spells fields in a URL. */
function treeReads(conversation: string, directory?: string) {
  const base = `/conversations/${encodeURIComponent(conversation)}/changes`
  const tree: Record<string, string> = directory === undefined ? {} : { directory }
  const routeOf = () => directRouteOn(conversation, null)
  type Query = GitQuery | Extract<GitFile, { kind: 'sides' }>

  async function read<T>(query: Query, schema: z.ZodType<T>, signal?: AbortSignal) {
    try {
      return await eitherPath(routeOf, async (peer, route) => {
        const scope = { ...route.scope, ...tree }
        const { readAt, bytes } = await directBody(peer, route, query.kind === 'sides'
          ? { ...scope, op: 'git_file', file: query }
          : { ...scope, op: 'git', query }, signal)
        try {
          return { value: schema.parse(JSON.parse(new TextDecoder().decode(bytes))), readAt, bytes: bytes.length }
        } catch {
          throw new ChannelFailed('The Git answer did not match the request')
        }
      }, async () => {
        const relay = () => {
          if (query.kind === 'repositories') {
            const body = repositoriesRequestSchema.parse({ paths: query.paths })
            return apiRequest(`${base}/repositories`, { method: 'POST', ...jsonBody(body), signal })
          }
          const { kind, ...fields } = query
          const path = kind === 'changes' ? '' : kind === 'sides' ? '/file' : `/${kind}`
          const params = new URLSearchParams(tree)
          for (const [key, value] of Object.entries(fields)) {
            if (typeof value === 'string')
              params.set(key, value)
          }
          return apiRequest(`${base}${path}${params.size ? `?${params}` : ''}`, { signal })
        }
        const response = await relay()
        return { ...await readSizedResponse(response, schema), readAt: readAtOf(response.headers) }
      }, 'git', (answer) => answer.bytes)
    } catch (error) {
      throw fileBrowserError(error)
    }
  }

  return {
    read,
    sides: (path: string, from?: string, commit?: string) => read({
      kind: 'sides', path, ...(from !== undefined && { from }), ...(commit !== undefined && { commit }),
    }, changeSidesSchema),
    contents: (commit?: string) => rawFileContents(`${base}/raw`, { ...tree, ...(commit !== undefined && { commit }) }),
  }
}

export function workingTreeReads(conversation: string, directory?: string): ChangeReads {
  const { read, sides, contents } = treeReads(conversation, directory)
  return {
    async list() {
      const { value: { files, truncated, repository }, readAt } = await read({ kind: 'changes' }, workingTreeChangesSchema)
      return { value: { files, truncated, repository }, readAt }
    },
    sides,
    committed: contents(),
  }
}

export function historyReads(conversation: string, directory?: string): HistoryReads {
  const { read, sides, contents } = treeReads(conversation, directory)
  return {
    branches: () => read({ kind: 'branches' }, gitBranchesSchema),
    log: (branch, after) => read({ kind: 'log', ...(branch !== null && { branch }), ...(after && { after }) }, gitLogSchema),
    commit: (commit) => read({ kind: 'commit', commit }, gitCommitSchema),
    sides: (commit, path, from) => sides(path, from, commit),
    contents,
  }
}

/** Repositories in the working tree and those holding the agents' directories. */
export async function readRepositories(conversation: string, directories: readonly string[], signal: AbortSignal): Promise<GitRepositories> {
  const { value } = await treeReads(conversation).read({ kind: 'repositories', paths: [...directories] }, gitRepositoriesSchema, signal)
  return value
}

/**
 * The texts of the blobs read so far, for the page's lifetime: a blob's bytes
 * never change, so the Change view reads each once to draw its diffs. A
 * read that fails is dropped, so the next one tries again.
 */
const blobTexts = new Map<string, Promise<string>>()

function blobText(blob: string): Promise<string> {
  let text = blobTexts.get(blob)
  if (!text) {
    text = apiRequest(`/blobs/${encodeURIComponent(blob)}`).then((response) => response.text())
    blobTexts.set(blob, text)
    text.catch(() => blobTexts.delete(blob))
  }
  return text
}

/**
 * Reads both sides of a tool call's edit from the blob route, by the blobs
 * its view names (`crates/agent-store/src/media.rs`), without the device; null
 * when the user's namespace no longer holds one of them. The copies are
 * text, since only text is stored. The read itself is shared and kept, so
 * `signal` only stops this caller's wait.
 */
export const readEditCopies: ReadCallChange = async (copies, signal) => {
  try {
    const [original, modified] = await Promise.all([blobText(copies.original), blobText(copies.modified)])
    signal?.throwIfAborted()
    return { original, modified }
  } catch (error) {
    if (error instanceof ApiError && error.code === 'not_found') {
      return null
    }
    throw error
  }
}
