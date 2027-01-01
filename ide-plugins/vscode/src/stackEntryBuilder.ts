import * as path from 'node:path'
import { getCommentBlock, normalizePath } from '../../../protocol/ts/blockclipParser'
import type { StackEntry } from './clipStackStore'
import type { IngestPipeEntry } from './relayPipeClient'

export type BuiltStackEntry =
  { relativePath: string; kind: 'bytes'; bytes: Uint8Array } | { relativePath: string; kind: 'text'; text: string }

export interface BuildMergedStackOptions<T extends StackEntry> {
  readWholeFile: (item: T, remainingBytes: number) => Promise<Uint8Array | null>
  maxBytes?: number
  overflowMessage?: string
  isCancelled?: () => boolean
}

export function formatStackSnippetHeader(
  relativePath: string,
  language: string | undefined,
  lineRange: string | undefined
): string {
  if (!lineRange) return ''
  const baseName = relativePath.split('/').pop() || ''
  const dotIdx = baseName.lastIndexOf('.')
  const ext = dotIdx > 0 ? baseName.slice(dotIdx + 1).toLowerCase() : ''
  if (ext === 'json' || (!ext && language?.toLowerCase() === 'json')) return ''
  return `${getCommentBlock(relativePath, language || ext, `Snippet (${lineRange})`)}\n`
}

export async function buildMergedStackEntries<T extends StackEntry>(
  items: T[],
  options: BuildMergedStackOptions<T>
): Promise<BuiltStackEntry[] | null> {
  const { readWholeFile, maxBytes = 0, overflowMessage = 'Stack size limit exceeded', isCancelled } = options
  const snippetBuckets = new Map<string, string[]>()
  const wholeFileEntries = new Map<string, Uint8Array>()
  let runningRaw = 0
  const enforceLimit = maxBytes > 0
  const scanBudget = enforceLimit ? maxBytes * 4 : Number.MAX_SAFE_INTEGER

  for (const item of items) {
    if (isCancelled?.()) return null
    const rawRel = item.relativePath || path.basename(item.fsPath || '')
    const rel = normalizePath(rawRel)
    if (!rel) continue

    if (item.isSnippet && typeof item.snippetContent === 'string') {
      const header = formatStackSnippetHeader(rel, item.language, item.lineRange)
      const text = `${header}${item.snippetContent}`
      const existing = snippetBuckets.get(rel) ?? []
      existing.push(text)
      snippetBuckets.set(rel, existing)
      runningRaw += Buffer.byteLength(text, 'utf8')
      if (enforceLimit && runningRaw > scanBudget) {
        throw new Error(overflowMessage)
      }
    } else {
      const prevBytes = wholeFileEntries.get(rel)
      const effectiveRunning = runningRaw - (prevBytes?.byteLength ?? 0)
      const remaining = enforceLimit ? scanBudget - effectiveRunning : Number.MAX_SAFE_INTEGER
      const bytes = await readWholeFile(item, remaining)
      if (!bytes) continue
      runningRaw = effectiveRunning + bytes.byteLength
      if (enforceLimit && runningRaw > scanBudget) {
        throw new Error(overflowMessage)
      }
      wholeFileEntries.set(rel, bytes)
    }
  }

  if (isCancelled?.()) return null

  const entries: BuiltStackEntry[] = []
  for (const [rel, bytes] of wholeFileEntries.entries()) {
    entries.push({ relativePath: rel, kind: 'bytes', bytes })
  }
  for (const [rel, parts] of snippetBuckets.entries()) {
    if (!wholeFileEntries.has(rel)) {
      entries.push({ relativePath: rel, kind: 'text', text: parts.join('\n\n') })
    }
  }
  return entries
}

export function toIngestPipeEntries(entries: BuiltStackEntry[]): IngestPipeEntry[] {
  return entries.map((entry) => {
    if (entry.kind === 'bytes') {
      const buf = Buffer.from(entry.bytes.buffer, entry.bytes.byteOffset, entry.bytes.byteLength)
      return {
        relativePath: entry.relativePath,
        contentBase64: buf.toString('base64')
      }
    }
    return {
      relativePath: entry.relativePath,
      contentUtf8: entry.text
    }
  })
}
