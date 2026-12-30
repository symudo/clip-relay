import { normalizePath } from './blockclipParser'

export interface ZipInputEntry {
  relativePath: string
  content: string | Uint8Array
}

export interface ZipBuildOptions {
  deflateRaw?: (bytes: Uint8Array) => Promise<Uint8Array | null> | Uint8Array | null
  now?: Date
}

export interface ZipAssembleOptions {
  now?: Date
}

export interface PreparedZipEntry {
  path: string
  nameBytes: Uint8Array
  rawLength: number
  crc: number
  method: 0 | 8
  payload: Uint8Array
  archiveEntryBytes: number
}

export interface ZipBuildResult {
  bytes: Uint8Array
  fileCount: number
  engine: string
}

export const ZIP_MAX_ENTRIES = 65535
export const ZIP_LOCAL_HEADER_SIZE = 30
export const ZIP_CENTRAL_HEADER_SIZE = 46
export const ZIP_EOCD_SIZE = 22
const ZIP_MAX_UINT32 = 0xffffffff
const SHARED_ENCODER = typeof TextEncoder !== 'undefined' ? new TextEncoder() : null

const ALREADY_COMPRESSED_EXTS = new Set([
  'png',
  'jpg',
  'jpeg',
  'gif',
  'webp',
  'avif',
  'heic',
  'mp3',
  'aac',
  'ogg',
  'flac',
  'm4a',
  'mp4',
  'webm',
  'mkv',
  'mov',
  'zip',
  'gz',
  'tgz',
  'bz2',
  'xz',
  '7z',
  'rar',
  'zst',
  'pdf',
  'docx',
  'xlsx',
  'pptx',
  'odt',
  'ods',
  'odp',
  'jar',
  'war',
  'apk',
  'woff',
  'woff2'
])

function isAlreadyCompressedPath(relPath: string): boolean {
  const base = relPath.split('/').pop() || ''
  const dot = base.lastIndexOf('.')
  if (dot < 0) return false
  return ALREADY_COMPRESSED_EXTS.has(base.slice(dot + 1).toLowerCase())
}

function encodeUtf8Bytes(str: string): Uint8Array {
  if (SHARED_ENCODER) return SHARED_ENCODER.encode(str)
  const buf = Buffer.from(str, 'utf8')
  return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength)
}

const CRC32_TABLE = (() => {
  const table = new Uint32Array(256)
  for (let i = 0; i < 256; i++) {
    let c = i
    for (let k = 0; k < 8; k++) {
      c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1
    }
    table[i] = c >>> 0
  }
  return table
})()

export function computeCrc32(bytes: Uint8Array): number {
  let crc = 0xffffffff
  for (let i = 0; i < bytes.length; i++) {
    crc = CRC32_TABLE[(crc ^ bytes[i]) & 0xff] ^ (crc >>> 8)
  }
  return (crc ^ 0xffffffff) >>> 0
}

async function defaultBrowserDeflateRaw(bytes: Uint8Array): Promise<Uint8Array | null> {
  if (typeof CompressionStream !== 'function') return null
  try {
    const cs = new CompressionStream('deflate-raw')
    const writer = cs.writable.getWriter()
    const writePromise = writer.write(bytes as unknown as BufferSource).then(() => writer.close())
    const reader = cs.readable.getReader()
    const chunks: Uint8Array[] = []
    let totalLen = 0
    for (;;) {
      const { value, done } = await reader.read()
      if (done) break
      if (value) {
        chunks.push(value)
        totalLen += value.byteLength
      }
    }
    await writePromise
    const merged = new Uint8Array(totalLen)
    let offset = 0
    for (const chunk of chunks) {
      merged.set(chunk, offset)
      offset += chunk.byteLength
    }
    return merged
  } catch {
    return null
  }
}

function encodeDosTimeDate(now: Date): { dosTime: number; dosDate: number } {
  const dosYear = Math.min(127, Math.max(0, now.getFullYear() - 1980))
  const dosTime = (now.getHours() << 11) | (now.getMinutes() << 5) | (now.getSeconds() >> 1)
  const dosDate = (dosYear << 9) | ((now.getMonth() + 1) << 5) | now.getDate()
  return { dosTime, dosDate }
}

export function calculateZipEntryArchiveBytes(entry: Pick<PreparedZipEntry, 'nameBytes' | 'payload'>): number {
  return (
    ZIP_LOCAL_HEADER_SIZE +
    entry.nameBytes.byteLength +
    entry.payload.byteLength +
    ZIP_CENTRAL_HEADER_SIZE +
    entry.nameBytes.byteLength
  )
}

export function calculateZipArchiveSize(
  entries: ReadonlyArray<Pick<PreparedZipEntry, 'nameBytes' | 'payload'>>
): number {
  let total = ZIP_EOCD_SIZE
  for (const entry of entries) {
    total += calculateZipEntryArchiveBytes(entry)
  }
  return total
}

export async function prepareZipEntry(
  entry: ZipInputEntry,
  options: Pick<ZipBuildOptions, 'deflateRaw'> = {}
): Promise<PreparedZipEntry | null> {
  const path = normalizePath(entry.relativePath)
  if (!path) return null

  const rawBytes = typeof entry.content === 'string' ? encodeUtf8Bytes(entry.content) : entry.content
  if (rawBytes.byteLength > ZIP_MAX_UINT32) {
    throw new Error(`File exceeds 4GB ZIP32 limit: ${path}`)
  }

  const nameBytes = encodeUtf8Bytes(path)
  const crc = computeCrc32(rawBytes)
  const deflateFn = options.deflateRaw ?? defaultBrowserDeflateRaw

  let method: 0 | 8 = 0 // STORE
  let payload = rawBytes
  if (rawBytes.byteLength >= 32 && !isAlreadyCompressedPath(path)) {
    const deflated = await deflateFn(rawBytes)
    if (deflated && deflated.byteLength < rawBytes.byteLength) {
      method = 8 // DEFLATE
      payload = deflated
    }
  }

  return {
    path,
    nameBytes,
    rawLength: rawBytes.byteLength,
    crc,
    method,
    payload,
    archiveEntryBytes: calculateZipEntryArchiveBytes({ nameBytes, payload })
  }
}

export async function prepareZipEntries(
  entries: ZipInputEntry[],
  options: Pick<ZipBuildOptions, 'deflateRaw'> = {}
): Promise<PreparedZipEntry[]> {
  const seen = new Set<string>()
  const prepared: PreparedZipEntry[] = []
  for (const entry of entries) {
    const path = normalizePath(entry.relativePath)
    if (!path || seen.has(path)) continue
    seen.add(path)
    const item = await prepareZipEntry({ relativePath: path, content: entry.content }, options)
    if (item) prepared.push(item)
  }
  return prepared
}

export function assembleZipArchive(
  entries: ReadonlyArray<PreparedZipEntry>,
  options: ZipAssembleOptions = {}
): ZipBuildResult {
  if (entries.length > ZIP_MAX_ENTRIES) {
    throw new Error(`ZIP entry count exceeds standard limit (${ZIP_MAX_ENTRIES})`)
  }

  const { dosTime, dosDate } = encodeDosTimeDate(options.now ?? new Date())

  const localParts: Uint8Array[] = []
  const centralParts: Uint8Array[] = []
  let offset = 0
  let usedDeflate = false

  for (const item of entries) {
    if (item.rawLength > ZIP_MAX_UINT32) {
      throw new Error(`File exceeds 4GB ZIP32 limit: ${item.path}`)
    }
    if (offset > ZIP_MAX_UINT32) {
      throw new Error('ZIP archive offset exceeds 4GB ZIP32 limit')
    }
    if (item.method === 8) {
      usedDeflate = true
    }

    const { nameBytes, crc, method, payload, rawLength } = item

    // Local File Header (30 bytes + name)
    const localHeader = new Uint8Array(ZIP_LOCAL_HEADER_SIZE + nameBytes.byteLength)
    const lv = new DataView(localHeader.buffer)
    lv.setUint32(0, 0x04034b50, true)
    lv.setUint16(4, 20, true) // version needed
    lv.setUint16(6, 0x0800, true) // UTF-8 filename flag
    lv.setUint16(8, method, true)
    lv.setUint16(10, dosTime, true)
    lv.setUint16(12, dosDate, true)
    lv.setUint32(14, crc, true)
    lv.setUint32(18, payload.byteLength, true)
    lv.setUint32(22, rawLength, true)
    lv.setUint16(26, nameBytes.byteLength, true)
    lv.setUint16(28, 0, true)
    localHeader.set(nameBytes, ZIP_LOCAL_HEADER_SIZE)

    localParts.push(localHeader, payload)

    // Central Directory Header (46 bytes + name)
    const centralHeader = new Uint8Array(ZIP_CENTRAL_HEADER_SIZE + nameBytes.byteLength)
    const cv = new DataView(centralHeader.buffer)
    cv.setUint32(0, 0x02014b50, true)
    cv.setUint16(4, 20, true) // version made by
    cv.setUint16(6, 20, true) // version needed
    cv.setUint16(8, 0x0800, true) // UTF-8 flag
    cv.setUint16(10, method, true)
    cv.setUint16(12, dosTime, true)
    cv.setUint16(14, dosDate, true)
    cv.setUint32(16, crc, true)
    cv.setUint32(20, payload.byteLength, true)
    cv.setUint32(24, rawLength, true)
    cv.setUint16(28, nameBytes.byteLength, true)
    cv.setUint16(30, 0, true)
    cv.setUint16(32, 0, true)
    cv.setUint16(34, 0, true)
    cv.setUint16(36, 0, true)
    cv.setUint32(38, 0, true)
    cv.setUint32(42, offset, true)
    centralHeader.set(nameBytes, ZIP_CENTRAL_HEADER_SIZE)
    centralParts.push(centralHeader)

    offset += localHeader.byteLength + payload.byteLength
  }

  let centralSize = 0
  for (const part of centralParts) centralSize += part.byteLength
  if (offset > ZIP_MAX_UINT32 || centralSize > ZIP_MAX_UINT32) {
    throw new Error('ZIP central directory exceeds 4GB ZIP32 limit')
  }

  // End of Central Directory Record (22 bytes)
  const eocd = new Uint8Array(ZIP_EOCD_SIZE)
  const ev = new DataView(eocd.buffer)
  ev.setUint32(0, 0x06054b50, true)
  ev.setUint16(4, 0, true)
  ev.setUint16(6, 0, true)
  ev.setUint16(8, entries.length, true)
  ev.setUint16(10, entries.length, true)
  ev.setUint32(12, centralSize, true)
  ev.setUint32(16, offset, true)
  ev.setUint16(20, 0, true)

  const totalSize = offset + centralSize + eocd.byteLength
  const out = new Uint8Array(totalSize)
  let pos = 0
  for (const part of localParts) {
    out.set(part, pos)
    pos += part.byteLength
  }
  for (const part of centralParts) {
    out.set(part, pos)
    pos += part.byteLength
  }
  out.set(eocd, pos)

  return {
    bytes: out,
    fileCount: entries.length,
    engine: usedDeflate ? 'Native DEFLATE' : 'Native STORE'
  }
}

export async function buildZipArchive(
  entries: ZipInputEntry[],
  options: ZipBuildOptions = {}
): Promise<ZipBuildResult> {
  const seen = new Set<string>()
  const uniqueEntries: ZipInputEntry[] = []
  for (const entry of entries) {
    const path = normalizePath(entry.relativePath)
    if (!path || seen.has(path)) continue
    seen.add(path)
    uniqueEntries.push({ relativePath: path, content: entry.content })
  }

  if (uniqueEntries.length > ZIP_MAX_ENTRIES) {
    throw new Error(`ZIP entry count exceeds standard limit (${ZIP_MAX_ENTRIES})`)
  }

  const prepared: PreparedZipEntry[] = []
  for (const entry of uniqueEntries) {
    const item = await prepareZipEntry(entry, options)
    if (item) prepared.push(item)
  }

  return assembleZipArchive(prepared, { now: options.now })
}
