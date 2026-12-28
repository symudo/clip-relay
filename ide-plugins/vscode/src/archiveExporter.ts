import * as path from 'node:path'
import { promisify } from 'node:util'
import * as zlib from 'node:zlib'
import * as vscode from 'vscode'
import { DEFAULT_ARCHIVE_MAX_BYTES, encodeArchiveParts } from '../../../protocol/ts/archiveEnvelope'
import { getCommentBlock, normalizePath } from '../../../protocol/ts/blockclipParser'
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

function computeCommonParentDir(uris: vscode.Uri[]): string | null {
  const dirs = uris.filter((u) => u.fsPath).map((u) => path.dirname(u.fsPath).replace(/\\/g, '/').replace(/\/+$/, ''))
  if (dirs.length === 0) return null
  if (dirs.length === 1) return dirs[0]
  let parts = dirs[0].split('/')
  for (let i = 1; i < dirs.length; i++) {
    const segs = dirs[i].split('/')
    let k = 0
    while (k < parts.length && k < segs.length && normalizePathKey(parts[k]) === normalizePathKey(segs[k])) {
      k++
    }
    parts = parts.slice(0, k)
    if (parts.length === 0) return null
  }
  return parts.join('/') || null
}

function getRelativePathForUri(uri: vscode.Uri, fallbackRootDir: string | null): string {
  const folder = vscode.workspace.getWorkspaceFolder(uri)
  if (folder) {
    const multiRoot = (vscode.workspace.workspaceFolders?.length ?? 0) > 1
    const rel = vscode.workspace.asRelativePath(uri, multiRoot)
    return normalizePath(rel || path.basename(uri.fsPath) || 'file.bin')
  }
  const normalizedFs = (uri.fsPath || '').replace(/\\/g, '/')
  if (fallbackRootDir) {
    const rootNorm = normalizePathKey(fallbackRootDir)
    const fileNorm = normalizePathKey(normalizedFs)
    if (fileNorm.startsWith(`${rootNorm}/`) && normalizedFs.length > fallbackRootDir.length + 1) {
      return normalizePath(normalizedFs.slice(fallbackRootDir.length + 1))
    }
  }
  return normalizePath(path.basename(uri.fsPath || uri.path) || 'file.bin')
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
  // Only read in-memory editor text when unsaved (dirty); saved files read lossless disk bytes
  // so non-UTF-8 encodings, UTF-8 BOM, and original CRLF/LF line endings are never altered.
  if (openDoc?.isDirty) {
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
  const enforceLimit = maxBytes > 0
  // Allow up to 4x raw bytes during filtered scan (code compresses ~75-85%); strictly enforce maxBytes on final ZIP
  const scanBudget = enforceLimit ? maxBytes * 4 : Number.MAX_SAFE_INTEGER
  const overflowMsg = `过滤 .gitignore 后待打包内容超过上限 ${formatBytes(maxBytes)}，请在 ClipRelay 设置中调大上限或设为 0（不限制）`

  const outsideUris = uris.filter((u) => !vscode.workspace.getWorkspaceFolder(u))
  const fallbackRootDir = outsideUris.length > 1 ? computeCommonParentDir(outsideUris) : null

  for (const uri of uris) {
    if (token?.isCancellationRequested) return null
    const rel = getRelativePathForUri(uri, fallbackRootDir)
    if (!rel || seen.has(rel)) continue
    const remaining = enforceLimit ? scanBudget - runningRaw : Number.MAX_SAFE_INTEGER
    const bytes = await readUriBytesDirtyFirst(uri, remaining, overflowMsg)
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

  if (enforceLimit && zip.bytes.byteLength > maxBytes) {
    throw new Error(
      `打包后归档体积 ${formatBytes(zip.bytes.byteLength)} 超过上限 ${formatBytes(maxBytes)}，请在 ClipRelay 设置中调大上限或设为 0（不限制）`
    )
  }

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
    partRawBytes: Math.max(zip.bytes.byteLength, 64 * 1024)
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
  const enforceLimit = maxBytes > 0
  const scanBudget = enforceLimit ? maxBytes * 4 : Number.MAX_SAFE_INTEGER
  const overflowMsg = `暂存栈总大小超过上限 ${formatBytes(maxBytes)}，请在 ClipRelay 设置中调大上限或设为 0（不限制）`

  for (const item of items) {
    if (token?.isCancellationRequested) return null
    const rel = normalizePath(item.relativePath)
    if (!rel) continue

    if (item.isSnippet && typeof item.snippetContent === 'string') {
      const ext = (rel.split('/').pop() || '').split('.').pop()?.toLowerCase() || ''
      const header =
        item.lineRange && ext !== 'json'
          ? `${getCommentBlock(rel, item.language || ext, `Snippet (${item.lineRange})`)}\n`
          : ''
      const text = `${header}${item.snippetContent}`
      const existing = snippetBuckets.get(rel) ?? []
      existing.push(text)
      snippetBuckets.set(rel, existing)
      runningRaw += Buffer.byteLength(text, 'utf8')
      if (enforceLimit && runningRaw > scanBudget) {
        throw new Error(overflowMsg)
      }
    } else {
      const prevBytes = binaryEntries.get(rel)
      const effectiveRunning = runningRaw - (prevBytes?.byteLength ?? 0)
      const remaining = enforceLimit ? scanBudget - effectiveRunning : Number.MAX_SAFE_INTEGER
      const bytes = await readUriBytesDirtyFirst(item.uri, remaining, overflowMsg)
      if (!bytes) continue
      runningRaw = effectiveRunning + bytes.byteLength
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

  if (enforceLimit && zip.bytes.byteLength > maxBytes) {
    throw new Error(
      `暂存栈打包后体积 ${formatBytes(zip.bytes.byteLength)} 超过上限 ${formatBytes(maxBytes)}，请在 ClipRelay 设置中调大上限或设为 0（不限制）`
    )
  }

  if (token?.isCancellationRequested) return null

  const { fileName } = inferArchiveFileName(
    entries.map((e) => e.relativePath),
    '.zip'
  )
  const { parts } = await encodeArchiveParts(zip.bytes, {
    name: fileName,
    files: zip.fileCount,
    mediaCount,
    partRawBytes: Math.max(zip.bytes.byteLength, 64 * 1024)
  })

  return {
    envelopeText: parts[0],
    archiveName: fileName,
    fileCount: zip.fileCount,
    mediaCount,
    zipBytesLength: zip.bytes.byteLength
  }
}
