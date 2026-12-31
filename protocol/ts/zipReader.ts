import { isSensitivePath, normalizePath } from './blockclipParser'
import { MAX_SECRET_SCAN_BYTES, scanTextForSecrets } from './secretScanner'
import { computeCrc32 } from './zipBuilder'

export interface ExtractedZipFile {
  relativePath: string
  bytes: Uint8Array
  isBinary: boolean
  isMedia: boolean
  isSensitive: boolean
  mimeType: string
  language: string
  textContent?: string
  secretMatchCount?: number
  secretRules?: string[]
}

export interface ZipManifestEntry {
  relativePath: string
  isBinary: boolean
  isMedia: boolean
  isSensitive: boolean
  compressedSize: number
  uncompressedSize: number
  compressionMethod: number
}

export interface ZipReadOptions {
  inflateRaw?: (bytes: Uint8Array) => Promise<Uint8Array> | Uint8Array
  verifyCrc?: boolean
}

const KNOWN_BINARY_EXTS = new Set([
  'png',
  'jpg',
  'jpeg',
  'gif',
  'webp',
  'avif',
  'bmp',
  'ico',
  'tif',
  'tiff',
  'pdf',
  'doc',
  'docx',
  'xls',
  'xlsx',
  'ppt',
  'pptx',
  'zip',
  'rar',
  '7z',
  'gz',
  'tar',
  'tgz',
  'xz',
  'mp3',
  'wav',
  'ogg',
  'm4a',
  'flac',
  'mp4',
  'mov',
  'webm',
  'avi',
  'mkv',
  'woff',
  'woff2',
  'ttf',
  'otf',
  'eot',
  'exe',
  'dll',
  'so',
  'dylib',
  'wasm',
  'class',
  'jar',
  'pyc',
  'db',
  'sqlite',
  'sqlite3',
  'bin',
  'dat'
])

const MEDIA_EXTS = new Set([
  'png',
  'jpg',
  'jpeg',
  'gif',
  'webp',
  'avif',
  'bmp',
  'ico',
  'svg',
  'pdf',
  'doc',
  'docx',
  'xls',
  'xlsx',
  'ppt',
  'pptx',
  'mp3',
  'wav',
  'mp4',
  'webm',
  'mov'
])

const MIME_MAP: Record<string, string> = {
  png: 'image/png',
  jpg: 'image/jpeg',
  jpeg: 'image/jpeg',
  gif: 'image/gif',
  webp: 'image/webp',
  avif: 'image/avif',
  bmp: 'image/bmp',
  ico: 'image/x-icon',
  svg: 'image/svg+xml',
  pdf: 'application/pdf',
  doc: 'application/msword',
  docx: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
  xls: 'application/vnd.ms-excel',
  xlsx: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
  ppt: 'application/vnd.ms-powerpoint',
  pptx: 'application/vnd.openxmlformats-officedocument.presentationml.presentation',
  zip: 'application/zip',
  json: 'application/json',
  md: 'text/markdown',
  markdown: 'text/markdown',
  txt: 'text/plain',
  csv: 'text/csv',
  html: 'text/html',
  htm: 'text/html',
  xml: 'application/xml',
  css: 'text/css',
  js: 'text/javascript',
  mjs: 'text/javascript',
  ts: 'text/typescript',
  py: 'text/x-python',
  mp3: 'audio/mpeg',
  wav: 'audio/wav',
  mp4: 'video/mp4',
  webm: 'video/webm'
}

const LANG_MAP: Record<string, string> = {
  ts: 'typescript',
  tsx: 'tsx',
  js: 'javascript',
  jsx: 'jsx',
  mjs: 'javascript',
  cjs: 'javascript',
  py: 'python',
  rs: 'rust',
  go: 'go',
  java: 'java',
  kt: 'kotlin',
  kts: 'kotlin',
  c: 'c',
  h: 'c',
  cpp: 'cpp',
  cc: 'cpp',
  hpp: 'cpp',
  cs: 'csharp',
  json: 'json',
  md: 'markdown',
  markdown: 'markdown',
  yml: 'yaml',
  yaml: 'yaml',
  toml: 'toml',
  xml: 'xml',
  html: 'html',
  htm: 'html',
  css: 'css',
  scss: 'scss',
  less: 'less',
  vue: 'vue',
  svelte: 'svelte',
  sql: 'sql',
  sh: 'bash',
  bash: 'bash',
  ps1: 'powershell',
  txt: 'plaintext',
  log: 'plaintext'
}

export function inferMimeFromPath(relPath: string): string {
  const base = (relPath.split('/').pop() || '').toLowerCase()
  const ext = base.includes('.') ? base.split('.').pop() || '' : ''
  return MIME_MAP[ext] || 'application/octet-stream'
}

export function inferLanguageFromPath(relPath: string): string {
  const base = (relPath.split('/').pop() || '').toLowerCase()
  if (base === 'dockerfile' || base.startsWith('dockerfile.')) return 'dockerfile'
  if (base === 'makefile') return 'makefile'
  const ext = base.includes('.') ? base.split('.').pop() || '' : ''
  return LANG_MAP[ext] || ext || 'plaintext'
}

function getPathExtension(relPath: string): string {
  const base = (relPath.split('/').pop() || '').toLowerCase()
  return base.includes('.') ? base.split('.').pop() || '' : ''
}

export function isKnownBinaryPath(relPath: string): boolean {
  return KNOWN_BINARY_EXTS.has(getPathExtension(relPath))
}

export function detectBinaryBytes(relPath: string, bytes: Uint8Array): boolean {
  if (isKnownBinaryPath(relPath)) return true
  const checkLen = Math.min(bytes.byteLength, 8192)
  let suspicious = 0
  for (let i = 0; i < checkLen; i++) {
    const b = bytes[i]
    if (b === 0) return true
    if (b < 7 || (b > 14 && b < 32 && b !== 27)) suspicious++
  }
  return checkLen > 0 && suspicious / checkLen > 0.15
}

export function isMediaPath(relPath: string): boolean {
  return MEDIA_EXTS.has(getPathExtension(relPath))
}

const DEFAULT_MAX_ZIP_EXTRACT_BYTES = 128 * 1024 * 1024

async function defaultBrowserInflateRaw(
  bytes: Uint8Array,
  maxBytes = DEFAULT_MAX_ZIP_EXTRACT_BYTES
): Promise<Uint8Array> {
  if (typeof DecompressionStream !== 'function') {
    throw new Error('DecompressionStream("deflate-raw") is unavailable in this runtime; pass options.inflateRaw')
  }
  const ds = new DecompressionStream('deflate-raw')
  const writer = ds.writable.getWriter()
  const writePromise = writer.write(bytes as unknown as BufferSource).then(() => writer.close())
  const reader = ds.readable.getReader()
  const chunks: Uint8Array[] = []
  let totalLen = 0
  try {
    for (;;) {
      const { value, done } = await reader.read()
      if (done) break
      if (value) {
        totalLen += value.byteLength
        if (totalLen > maxBytes) {
          await reader.cancel().catch(() => {})
          throw new Error(`ZIP entry decompressed size exceeds safety limit (${maxBytes} bytes)`)
        }
        chunks.push(value)
      }
    }
  } finally {
    await writePromise.catch(() => {})
  }
  const merged = new Uint8Array(totalLen)
  let offset = 0
  for (const chunk of chunks) {
    merged.set(chunk, offset)
    offset += chunk.byteLength
  }
  return merged
}

const utf8Decoder = typeof TextDecoder !== 'undefined' ? new TextDecoder('utf-8', { fatal: false }) : null

function decodeUtf8(bytes: Uint8Array): string {
  if (utf8Decoder) {
    return utf8Decoder.decode(bytes)
  }
  return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString('utf8')
}

function decodeTextStrictWithFallback(bytes: Uint8Array): string | null {
  if (typeof TextDecoder !== 'undefined') {
    try {
      return new TextDecoder('utf-8', { fatal: true }).decode(bytes)
    } catch {
      // Fallback to GB18030 (superset of GBK / GB2312) for legacy Windows source files
      try {
        return new TextDecoder('gb18030', { fatal: true }).decode(bytes)
      } catch {
        return null
      }
    }
  }
  return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString('utf8')
}

interface ParsedZipDirectoryEntry {
  relativePath: string
  method: number
  expectedCrc: number
  compSize: number
  uncompSize: number
  dataStart: number
  dataEnd: number
}

function parseZipDirectoryEntries(zipBytes: Uint8Array): ParsedZipDirectoryEntry[] {
  if (zipBytes.byteLength < 22) {
    throw new Error('ZIP buffer too small')
  }
  const view = new DataView(zipBytes.buffer, zipBytes.byteOffset, zipBytes.byteLength)

  // Locate End of Central Directory record (EOCD: 0x06054b50) with comment length check
  const minPos = Math.max(0, zipBytes.byteLength - 65557)
  let eocdPos = -1
  for (let pos = zipBytes.byteLength - 22; pos >= minPos; pos--) {
    if (
      view.getUint32(pos, true) === 0x06054b50 &&
      view.getUint16(pos + 20, true) === zipBytes.byteLength - (pos + 22)
    ) {
      eocdPos = pos
      break
    }
  }
  if (eocdPos < 0) {
    throw new Error('Invalid ZIP: EOCD signature not found')
  }

  const totalEntries = view.getUint16(eocdPos + 10, true)
  const centralSize = view.getUint32(eocdPos + 12, true)
  const centralOffset = view.getUint32(eocdPos + 16, true)
  if (totalEntries === 0xffff || centralSize === 0xffffffff || centralOffset === 0xffffffff) {
    throw new Error('暂不支持 ZIP64 超大归档格式，请分批打包或在 4GB/65535 文件以内使用')
  }
  if (centralOffset + centralSize > zipBytes.byteLength) {
    throw new Error('Invalid ZIP: central directory out of bounds')
  }

  const entries: ParsedZipDirectoryEntry[] = []
  const seenPaths = new Set<string>()
  let totalDeclaredUncompressedBytes = 0

  let cursor = centralOffset
  for (let i = 0; i < totalEntries; i++) {
    if (cursor + 46 > zipBytes.byteLength || view.getUint32(cursor, true) !== 0x02014b50) {
      throw new Error(`Invalid ZIP central directory header at entry ${i}`)
    }
    const flags = view.getUint16(cursor + 8, true)
    const method = view.getUint16(cursor + 10, true)
    const expectedCrc = view.getUint32(cursor + 16, true)
    const compSize = view.getUint32(cursor + 20, true)
    const uncompSize = view.getUint32(cursor + 24, true)
    const nameLen = view.getUint16(cursor + 28, true)
    const extraLen = view.getUint16(cursor + 30, true)
    const commentLen = view.getUint16(cursor + 32, true)
    const externalAttr = view.getUint32(cursor + 38, true)
    const localHeaderOffset = view.getUint32(cursor + 42, true)

    const nextCursor = cursor + 46 + nameLen + extraLen + commentLen
    if (nextCursor > zipBytes.byteLength) {
      throw new Error(`Invalid ZIP central directory header at entry ${i}`)
    }
    const rawName = decodeUtf8(zipBytes.subarray(cursor + 46, cursor + 46 + nameLen))
    cursor = nextCursor

    // Skip explicit directory entries (both POSIX '/' and Windows '\', plus DOS directory attribute)
    if (rawName.endsWith('/') || rawName.endsWith('\\') || ((externalAttr & 0x10) !== 0 && uncompSize === 0)) {
      continue
    }
    const relativePath = normalizePath(rawName)
    if (!relativePath || seenPaths.has(relativePath)) continue
    seenPaths.add(relativePath)

    if ((flags & 0x0001) !== 0) {
      throw new Error(`暂不支持读取加密 ZIP 条目：${relativePath}`)
    }
    if (compSize === 0xffffffff || uncompSize === 0xffffffff || localHeaderOffset === 0xffffffff) {
      throw new Error(`暂不支持 ZIP64 条目：${relativePath}`)
    }

    if (localHeaderOffset + 30 > zipBytes.byteLength || view.getUint32(localHeaderOffset, true) !== 0x04034b50) {
      throw new Error(`Invalid ZIP local file header for ${relativePath}`)
    }
    const localNameLen = view.getUint16(localHeaderOffset + 26, true)
    const localExtraLen = view.getUint16(localHeaderOffset + 28, true)
    const dataStart = localHeaderOffset + 30 + localNameLen + localExtraLen
    const dataEnd = dataStart + compSize
    if (dataEnd > zipBytes.byteLength) {
      throw new Error(`ZIP entry data out of bounds: ${relativePath}`)
    }

    const remainingBudget = DEFAULT_MAX_ZIP_EXTRACT_BYTES - totalDeclaredUncompressedBytes
    if (uncompSize > remainingBudget) {
      throw new Error(
        `ZIP total decompressed size exceeds safety limit (${DEFAULT_MAX_ZIP_EXTRACT_BYTES} bytes) at ${relativePath}`
      )
    }
    totalDeclaredUncompressedBytes += uncompSize

    if (method !== 0 && method !== 8) {
      throw new Error(`Unsupported ZIP compression method ${method} for ${relativePath}`)
    }

    entries.push({
      relativePath,
      method,
      expectedCrc,
      compSize,
      uncompSize,
      dataStart,
      dataEnd
    })
  }

  return entries
}

export function readZipManifest(zipBytes: Uint8Array): ZipManifestEntry[] {
  const entries = parseZipDirectoryEntries(zipBytes)
  return entries.map((entry) => {
    const isBinary = isKnownBinaryPath(entry.relativePath)
    const isMedia = isMediaPath(entry.relativePath) || isBinary
    return {
      relativePath: entry.relativePath,
      isBinary,
      isMedia,
      isSensitive: isSensitivePath(entry.relativePath),
      compressedSize: entry.compSize,
      uncompressedSize: entry.uncompSize,
      compressionMethod: entry.method
    }
  })
}

export async function readZipArchive(zipBytes: Uint8Array, options: ZipReadOptions = {}): Promise<ExtractedZipFile[]> {
  const directoryEntries = parseZipDirectoryEntries(zipBytes)
  const customInflate = options.inflateRaw
  const verifyCrc = options.verifyCrc !== false
  const out: ExtractedZipFile[] = []
  let totalExtractedBytes = 0

  for (const entry of directoryEntries) {
    const { relativePath, method, expectedCrc, uncompSize, dataStart, dataEnd } = entry
    const remainingBudget = DEFAULT_MAX_ZIP_EXTRACT_BYTES - totalExtractedBytes
    if (uncompSize > remainingBudget) {
      throw new Error(
        `ZIP total decompressed size exceeds safety limit (${DEFAULT_MAX_ZIP_EXTRACT_BYTES} bytes) at ${relativePath}`
      )
    }

    const compressedSlice = zipBytes.subarray(dataStart, dataEnd)
    let rawBytes: Uint8Array
    if (method === 0) {
      rawBytes = compressedSlice.slice()
    } else {
      rawBytes = customInflate
        ? await customInflate(compressedSlice)
        : await defaultBrowserInflateRaw(compressedSlice, remainingBudget)
    }

    if (rawBytes.byteLength > remainingBudget) {
      throw new Error(
        `ZIP total decompressed size exceeds safety limit (${DEFAULT_MAX_ZIP_EXTRACT_BYTES} bytes) at ${relativePath}`
      )
    }
    totalExtractedBytes += rawBytes.byteLength

    if (rawBytes.byteLength !== uncompSize) {
      throw new Error(`ZIP entry size mismatch for ${relativePath}: expected ${uncompSize}, got ${rawBytes.byteLength}`)
    }
    if (verifyCrc && computeCrc32(rawBytes) !== expectedCrc) {
      throw new Error(`ZIP CRC32 mismatch for ${relativePath}`)
    }

    let isBinary = detectBinaryBytes(relativePath, rawBytes)
    let decodedText: string | undefined
    if (!isBinary) {
      const text = decodeTextStrictWithFallback(rawBytes)
      if (text === null) {
        // Unrecognized non-UTF8 / non-GB18030 encoding: keep lossless raw bytes as binary attachment
        isBinary = true
      } else {
        decodedText = text
      }
    }
    const isMedia = isMediaPath(relativePath) || isBinary
    const mimeType = inferMimeFromPath(relativePath)
    const language = inferLanguageFromPath(relativePath)
    const secretScan =
      !isBinary && decodedText !== undefined
        ? scanTextForSecrets(decodedText)
        : { matchCount: 0, rules: [] as string[] }
    const isSensitive = isSensitivePath(relativePath) || secretScan.matchCount > 0

    out.push({
      relativePath,
      bytes: rawBytes,
      isBinary,
      isMedia,
      isSensitive,
      mimeType: isBinary ? mimeType : mimeType === 'application/octet-stream' ? 'text/plain' : mimeType,
      language,
      secretMatchCount: secretScan.matchCount,
      secretRules: secretScan.rules,
      ...(!isBinary && decodedText !== undefined ? { textContent: decodedText } : {})
    })
  }

  return out
}

/**
 * Lightweight selective secret scan for ZIP archives:
 * skips all known binary, media, and >512 KiB entries without inflating them,
 * only inflating small text entries and short-circuiting on the first secret match.
 */
export async function hasZipContentSecrets(zipBytes: Uint8Array, options: ZipReadOptions = {}): Promise<boolean> {
  const directoryEntries = parseZipDirectoryEntries(zipBytes)
  const customInflate = options.inflateRaw
  let totalScannedBytes = 0

  for (const entry of directoryEntries) {
    const { relativePath, method, uncompSize, dataStart, dataEnd } = entry
    if (
      isKnownBinaryPath(relativePath) ||
      isMediaPath(relativePath) ||
      uncompSize === 0 ||
      uncompSize > MAX_SECRET_SCAN_BYTES
    ) {
      continue
    }
    const remainingBudget = DEFAULT_MAX_ZIP_EXTRACT_BYTES - totalScannedBytes
    if (uncompSize > remainingBudget) {
      continue
    }
    const compressedSlice = zipBytes.subarray(dataStart, dataEnd)
    const rawBytes =
      method === 0
        ? compressedSlice.slice()
        : customInflate
          ? await customInflate(compressedSlice)
          : await defaultBrowserInflateRaw(compressedSlice, Math.min(remainingBudget, MAX_SECRET_SCAN_BYTES))
    totalScannedBytes += rawBytes.byteLength
    if (rawBytes.byteLength > MAX_SECRET_SCAN_BYTES || detectBinaryBytes(relativePath, rawBytes)) {
      continue
    }
    const decoded = decodeTextStrictWithFallback(rawBytes)
    if (decoded !== null && scanTextForSecrets(decoded).matchCount > 0) {
      return true
    }
  }
  return false
}
