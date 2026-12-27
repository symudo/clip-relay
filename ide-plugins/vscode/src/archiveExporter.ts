import { promisify } from 'node:util'
import * as zlib from 'node:zlib'
import * as vscode from 'vscode'
import { DEFAULT_ARCHIVE_MAX_BYTES, encodeArchiveParts } from '../../../protocol/ts/archiveEnvelope'
import { normalizePath } from '../../../protocol/ts/blockclipParser'
import { formatBytes, inferArchiveFileName } from '../../../protocol/ts/fileNaming'
import { buildZipArchive, type ZipInputEntry } from '../../../protocol/ts/zipBuilder'
import { detectBinaryBytes, isMediaPath } from '../../../protocol/ts/zipReader'
import type { ClipItem } from './clipStack'
import { normalizePathKey } from './formatter'

const deflateRawAsync = promisify(zlib.deflateRaw)

export interface ArchiveExportResult {
  envelopeText: string
  archiveName: string
  fileCount: number
  mediaCount: number
  zipBytesLength: number
}

function getRelativePathForUri(uri: vscode.Uri): string {
  const multiRoot = (vscode.workspace.workspaceFolders?.length ?? 0) > 1
  const rel = vscode.workspace.asRelativePath(uri, multiRoot)
  return normalizePath(rel || uri.fsPath.split(/[/\\]/).pop() || 'file.bin')
}

async function readUriBytesDirtyFirst(
  uri: vscode.Uri,
  remainingBytes: number,
  overflowMessage: string
): Promise<Uint8Array | null> {
  const targetStr = uri.toString()
  const targetKey = normalizePathKey(uri.fsPath)
  const openDoc = vscode.workspace.textDocuments.find(
    (d) =>
      d.uri.toString() === targetStr || (d.uri.scheme === uri.scheme && normalizePathKey(d.uri.fsPath) === targetKey)
  )
  if (openDoc) {
    const bytes = new TextEncoder().encode(openDoc.getText())
    if (bytes.byteLength > remainingBytes) {
      throw new Error(overflowMessage)
    }
    return bytes
  }
  try {
    const stat = await vscode.workspace.fs.stat(uri)
    if (stat.size > remainingBytes) {
      throw new Error(overflowMessage)
    }
  } catch (err) {
    if (err instanceof Error && err.message === overflowMessage) throw err
  }
  try {
    const bytes = await vscode.workspace.fs.readFile(uri)
    if (bytes.byteLength > remainingBytes) {
      throw new Error(overflowMessage)
    }
    return bytes
  } catch (err) {
    if (err instanceof Error && err.message === overflowMessage) throw err
    return null
  }
}

export async function exportUrisAsArchiveEnvelope(
  uris: vscode.Uri[],
  maxBytes = DEFAULT_ARCHIVE_MAX_BYTES,
  token?: vscode.CancellationToken
): Promise<ArchiveExportResult | null> {
  const entries: ZipInputEntry[] = []
  const seen = new Set<string>()
  let runningRaw = 0
  let mediaCount = 0
  const overflowMsg = `归档原始体积超过上限 ${formatBytes(maxBytes)}，请减少文件或调大设置上限`

  for (const uri of uris) {
    if (token?.isCancellationRequested) return null
    const rel = getRelativePathForUri(uri)
    if (!rel || seen.has(rel)) continue
    const bytes = await readUriBytesDirtyFirst(uri, maxBytes - runningRaw, overflowMsg)
    if (!bytes) continue
    seen.add(rel)
    runningRaw += bytes.byteLength
    if (detectBinaryBytes(rel, bytes) || isMediaPath(rel)) mediaCount++
    entries.push({ relativePath: rel, content: bytes })
  }

  if (token?.isCancellationRequested) return null
  if (entries.length === 0) {
    throw new Error('未收集到可打包的文件')
  }

  const zip = await buildZipArchive(entries, {
    deflateRaw: async (raw) => {
      if (token?.isCancellationRequested) throw new Error('CANCELLED')
      const buf = (await deflateRawAsync(raw, { level: 6 })) as Buffer
      return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength)
    }
  })

  if (token?.isCancellationRequested) return null
  const { fileName } = inferArchiveFileName(
    entries.map((e) => e.relativePath),
    '.zip'
  )
  const { parts } = await encodeArchiveParts(zip.bytes, {
    name: fileName,
    files: zip.fileCount,
    mediaCount,
    // Keep single-part envelope for IDE -> ClipRelay desktop transfer (ClipRelay handles chunking outbound to browser)
    partRawBytes: Math.max(zip.bytes.byteLength, maxBytes)
  })

  return {
    envelopeText: parts[0],
    archiveName: fileName,
    fileCount: zip.fileCount,
    mediaCount,
    zipBytesLength: zip.bytes.byteLength
  }
}

export async function exportStackItemsAsArchiveEnvelope(
  items: ClipItem[],
  maxBytes = DEFAULT_ARCHIVE_MAX_BYTES,
  token?: vscode.CancellationToken
): Promise<ArchiveExportResult | null> {
  const entries: ZipInputEntry[] = []
  const snippetBuckets = new Map<string, string[]>()
  const binaryEntries = new Map<string, Uint8Array>()
  let runningRaw = 0
  const overflowMsg = `暂存栈总大小超过上限 ${formatBytes(maxBytes)}`

  for (const item of items) {
    if (token?.isCancellationRequested) return null
    const rel = normalizePath(item.relativePath)
    if (!rel) continue

    if (item.isSnippet && typeof item.snippetContent === 'string') {
      const header = item.lineRange ? `// Snippet (${item.lineRange})\n` : ''
      const text = `${header}${item.snippetContent}`
      const existing = snippetBuckets.get(rel) ?? []
      existing.push(text)
      snippetBuckets.set(rel, existing)
      runningRaw += Buffer.byteLength(text, 'utf8')
      if (runningRaw > maxBytes) {
        throw new Error(overflowMsg)
      }
    } else {
      const bytes = await readUriBytesDirtyFirst(item.uri, maxBytes - runningRaw, overflowMsg)
      if (!bytes) continue
      runningRaw += bytes.byteLength
      binaryEntries.set(rel, bytes)
    }
  }

  let mediaCount = 0
  for (const [rel, bytes] of binaryEntries.entries()) {
    if (detectBinaryBytes(rel, bytes) || isMediaPath(rel)) mediaCount++
    entries.push({ relativePath: rel, content: bytes })
  }
  for (const [rel, parts] of snippetBuckets.entries()) {
    if (!binaryEntries.has(rel)) {
      entries.push({ relativePath: rel, content: parts.join('\n\n') })
    }
  }

  if (token?.isCancellationRequested) return null
  if (entries.length === 0) {
    throw new Error('暂存栈为空或无可读取文件')
  }

  const zip = await buildZipArchive(entries, {
    deflateRaw: async (raw) => {
      if (token?.isCancellationRequested) throw new Error('CANCELLED')
      const buf = (await deflateRawAsync(raw, { level: 6 })) as Buffer
      return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength)
    }
  })

  if (token?.isCancellationRequested) return null

  const { fileName } = inferArchiveFileName(
    entries.map((e) => e.relativePath),
    '.zip'
  )
  const { parts } = await encodeArchiveParts(zip.bytes, {
    name: fileName,
    files: zip.fileCount,
    mediaCount,
    partRawBytes: Math.max(zip.bytes.byteLength, maxBytes)
  })

  return {
    envelopeText: parts[0],
    archiveName: fileName,
    fileCount: zip.fileCount,
    mediaCount,
    zipBytesLength: zip.bytes.byteLength
  }
}
