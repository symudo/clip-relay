export const ARCHIVE_START_MARKER = '<<<CLIP-RELAY-ARCHIVE-V1>>>'
export const ARCHIVE_END_MARKER = '<<<END-CLIP-RELAY-ARCHIVE-V1>>>'
export const DEFAULT_ARCHIVE_MAX_BYTES = 50 * 1024 * 1024 // 50 MB
export const DEFAULT_PART_RAW_BYTES = 6 * 1024 * 1024 // 6 MB raw ZIP per part (~8 MB Base64)

export interface ArchiveEnvelopeHeader {
  v: 1
  id: string
  name: string
  part: number
  total: number
  rawSize: number
  sha256: string
  files?: number
  mediaCount?: number
}

export interface ParsedArchivePart {
  header: ArchiveEnvelopeHeader
  chunkBytes: Uint8Array
}

export interface ArchiveProbeResult {
  match: boolean
  header?: ArchiveEnvelopeHeader
}

export interface ReassemblyProgress {
  id: string
  name: string
  receivedParts: number[]
  total: number
  rawSize: number
  sha256: string
  files?: number
  mediaCount?: number
  complete: boolean
  zipBytes?: Uint8Array
}

export function bytesToBase64(bytes: Uint8Array): string {
  if (typeof Buffer !== 'undefined') {
    return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString('base64')
  }
  const chunkSize = 0x8000
  const parts: string[] = []
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const slice = bytes.subarray(i, Math.min(i + chunkSize, bytes.length))
    parts.push(String.fromCharCode(...slice))
  }
  return btoa(parts.join(''))
}

export function base64ToBytes(base64: string): Uint8Array {
  const cleaned = base64.replace(/\s+/g, '')
  if (typeof Buffer !== 'undefined') {
    const buf = Buffer.from(cleaned, 'base64')
    return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength)
  }
  const bin = atob(cleaned)
  const out = new Uint8Array(bin.length)
  for (let i = 0; i < bin.length; i++) {
    out[i] = bin.charCodeAt(i)
  }
  return out
}

// Pure-JS FIPS 180-4 SHA-256 fallback (works synchronously in Node, VS Code, and non-secure contexts)
const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
  0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
  0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
  0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
  0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
  0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
  0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2
])

export function sha256HexSync(data: Uint8Array): string {
  const len = data.byteLength
  const bitLenHi = Math.floor(len / 0x20000000)
  const bitLenLo = (len << 3) >>> 0
  const paddedLen = ((len + 9 + 63) & ~63) >>> 0
  const padded = new Uint8Array(paddedLen)
  padded.set(data, 0)
  padded[len] = 0x80
  const view = new DataView(padded.buffer)
  view.setUint32(paddedLen - 8, bitLenHi, false)
  view.setUint32(paddedLen - 4, bitLenLo, false)

  let h0 = 0x6a09e667
  let h1 = 0xbb67ae85
  let h2 = 0x3c6ef372
  let h3 = 0xa54ff53a
  let h4 = 0x510e527f
  let h5 = 0x9b05688c
  let h6 = 0x1f83d9ab
  let h7 = 0x5be0cd19

  const w = new Uint32Array(64)
  for (let offset = 0; offset < paddedLen; offset += 64) {
    for (let i = 0; i < 16; i++) {
      w[i] = view.getUint32(offset + i * 4, false)
    }
    for (let i = 16; i < 64; i++) {
      const s0 = ((w[i - 15] >>> 7) | (w[i - 15] << 25)) ^ ((w[i - 15] >>> 18) | (w[i - 15] << 14)) ^ (w[i - 15] >>> 3)
      const s1 = ((w[i - 2] >>> 17) | (w[i - 2] << 15)) ^ ((w[i - 2] >>> 19) | (w[i - 2] << 13)) ^ (w[i - 2] >>> 10)
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0
    }

    let a = h0
    let b = h1
    let c = h2
    let d = h3
    let e = h4
    let f = h5
    let g = h6
    let h = h7

    for (let i = 0; i < 64; i++) {
      const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7))
      const ch = (e & f) ^ (~e & g)
      const temp1 = (h + S1 + ch + SHA256_K[i] + w[i]) >>> 0
      const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10))
      const maj = (a & b) ^ (a & c) ^ (b & c)
      const temp2 = (S0 + maj) >>> 0

      h = g
      g = f
      f = e
      e = (d + temp1) >>> 0
      d = c
      c = b
      b = a
      a = (temp1 + temp2) >>> 0
    }

    h0 = (h0 + a) >>> 0
    h1 = (h1 + b) >>> 0
    h2 = (h2 + c) >>> 0
    h3 = (h3 + d) >>> 0
    h4 = (h4 + e) >>> 0
    h5 = (h5 + f) >>> 0
    h6 = (h6 + g) >>> 0
    h7 = (h7 + h) >>> 0
  }

  return [h0, h1, h2, h3, h4, h5, h6, h7].map((n) => n.toString(16).padStart(8, '0')).join('')
}

export async function sha256Hex(data: Uint8Array): Promise<string> {
  if (typeof crypto !== 'undefined' && crypto.subtle) {
    try {
      const buf = data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength) as ArrayBuffer
      const digest = await crypto.subtle.digest('SHA-256', buf)
      return Array.from(new Uint8Array(digest))
        .map((b) => b.toString(16).padStart(2, '0'))
        .join('')
    } catch {
      // Fallback to pure-JS implementation
    }
  }
  return sha256HexSync(data)
}

export interface EncodeArchiveOptions {
  name: string
  files?: number
  mediaCount?: number
  partRawBytes?: number
  transferId?: string
}

export async function encodeArchiveParts(
  zipBytes: Uint8Array,
  options: EncodeArchiveOptions
): Promise<{ parts: string[]; headerBase: Omit<ArchiveEnvelopeHeader, 'part'> }> {
  const rawSize = zipBytes.byteLength
  const sha256 = await sha256Hex(zipBytes)
  const id = options.transferId || sha256.slice(0, 16)
  const safeName = options.name.toLowerCase().endsWith('.zip') ? options.name : `${options.name}.zip`
  const requestedPart = options.partRawBytes ?? DEFAULT_PART_RAW_BYTES
  const partSize = requestedPart === 0 ? Math.max(1, rawSize) : Math.max(64 * 1024, requestedPart)
  const total = requestedPart === 0 ? 1 : Math.max(1, Math.ceil(rawSize / partSize))

  const parts: string[] = []
  for (let i = 0; i < total; i++) {
    const start = i * partSize
    const end = Math.min(start + partSize, rawSize)
    const slice = zipBytes.subarray(start, end)
    const header: ArchiveEnvelopeHeader = {
      v: 1,
      id,
      name: safeName,
      part: i + 1,
      total,
      rawSize,
      sha256,
      ...(typeof options.files === 'number' ? { files: options.files } : {}),
      ...(typeof options.mediaCount === 'number' ? { mediaCount: options.mediaCount } : {})
    }
    const body = bytesToBase64(slice)
    parts.push(`${ARCHIVE_START_MARKER}\n${JSON.stringify(header)}\n${body}\n${ARCHIVE_END_MARKER}`)
  }

  return {
    parts,
    headerBase: {
      v: 1,
      id,
      name: safeName,
      total,
      rawSize,
      sha256,
      ...(typeof options.files === 'number' ? { files: options.files } : {}),
      ...(typeof options.mediaCount === 'number' ? { mediaCount: options.mediaCount } : {})
    }
  }
}

export function probeArchiveEnvelope(text: string): ArchiveProbeResult {
  if (!text || text.length < ARCHIVE_START_MARKER.length + ARCHIVE_END_MARKER.length) {
    return { match: false }
  }
  const clean = (text.charCodeAt(0) === 0xfeff ? text.slice(1) : text).trim()
  if (!clean.startsWith(ARCHIVE_START_MARKER) || !clean.endsWith(ARCHIVE_END_MARKER)) {
    return { match: false }
  }
  const firstNl = clean.indexOf('\n')
  if (firstNl < 0) return { match: false }
  const secondNl = clean.indexOf('\n', firstNl + 1)
  if (secondNl < 0) return { match: false }
  const headerLine = clean.slice(firstNl + 1, secondNl).trim()
  try {
    const parsed = JSON.parse(headerLine) as Partial<ArchiveEnvelopeHeader>
    if (
      parsed.v !== 1 ||
      typeof parsed.id !== 'string' ||
      !parsed.id ||
      typeof parsed.name !== 'string' ||
      !parsed.name ||
      !Number.isInteger(parsed.part) ||
      !Number.isInteger(parsed.total) ||
      parsed.part! < 1 ||
      parsed.total! < 1 ||
      parsed.part! > parsed.total! ||
      parsed.total! > 512 ||
      !Number.isInteger(parsed.rawSize) ||
      parsed.rawSize! < 0 ||
      parsed.rawSize! > 512 * 1024 * 1024 ||
      typeof parsed.sha256 !== 'string' ||
      !/^[0-9a-f]{64}$/i.test(parsed.sha256)
    ) {
      return { match: false }
    }
    return {
      match: true,
      header: {
        v: 1,
        id: parsed.id,
        name: parsed.name,
        part: parsed.part!,
        total: parsed.total!,
        rawSize: parsed.rawSize!,
        sha256: parsed.sha256.toLowerCase(),
        files: typeof parsed.files === 'number' ? parsed.files : undefined,
        mediaCount: typeof parsed.mediaCount === 'number' ? parsed.mediaCount : undefined
      }
    }
  } catch {
    return { match: false }
  }
}

export function parseArchivePart(text: string): ParsedArchivePart {
  const probe = probeArchiveEnvelope(text)
  if (!probe.match || !probe.header) {
    throw new Error('Invalid CR-ARCHIVE-V1 envelope')
  }
  const clean = (text.charCodeAt(0) === 0xfeff ? text.slice(1) : text).trim()
  const firstNl = clean.indexOf('\n')
  const secondNl = clean.indexOf('\n', firstNl + 1)
  const endIdx = clean.lastIndexOf(ARCHIVE_END_MARKER)
  const body = clean.slice(secondNl + 1, endIdx).trim()
  const chunkBytes = base64ToBytes(body)
  return { header: probe.header, chunkBytes }
}

export async function decodeSinglePartArchive(text: string): Promise<{
  header: ArchiveEnvelopeHeader
  zipBytes: Uint8Array
}> {
  const parsed = parseArchivePart(text)
  if (parsed.header.total !== 1 || parsed.header.part !== 1) {
    throw new Error(`Expected single-part archive, received part ${parsed.header.part}/${parsed.header.total}`)
  }
  if (parsed.chunkBytes.byteLength !== parsed.header.rawSize) {
    throw new Error(
      `Archive size mismatch: expected ${parsed.header.rawSize} bytes, got ${parsed.chunkBytes.byteLength}`
    )
  }
  const actualHash = await sha256Hex(parsed.chunkBytes)
  if (actualHash !== parsed.header.sha256) {
    throw new Error(`Archive SHA-256 mismatch: expected ${parsed.header.sha256}, got ${actualHash}`)
  }
  return { header: parsed.header, zipBytes: parsed.chunkBytes }
}

export interface ReassemblerSnapshotEntry {
  header: ArchiveEnvelopeHeader
  parts: Array<[number, Uint8Array]>
  updatedAt: number
}

export type ReassemblerSnapshot = ReassemblerSnapshotEntry[]

interface PendingTransfer {
  header: ArchiveEnvelopeHeader
  parts: Map<number, Uint8Array>
  updatedAt: number
}

const MAX_PENDING_TRANSFERS = 4
const PENDING_TRANSFER_TTL_MS = 10 * 60 * 1000

export class ArchivePartReassembler {
  private readonly pending = new Map<string, PendingTransfer>()

  private pruneStale(now: number): void {
    for (const [id, entry] of this.pending) {
      if (now - entry.updatedAt >= PENDING_TRANSFER_TTL_MS) {
        this.pending.delete(id)
      }
    }
    while (this.pending.size >= MAX_PENDING_TRANSFERS) {
      let oldestId: string | null = null
      let oldestAt = Number.POSITIVE_INFINITY
      for (const [id, entry] of this.pending) {
        if (entry.updatedAt < oldestAt) {
          oldestAt = entry.updatedAt
          oldestId = id
        }
      }
      if (!oldestId) break
      this.pending.delete(oldestId)
    }
  }

  public async pushText(text: string): Promise<ReassemblyProgress> {
    const parsed = parseArchivePart(text)
    return this.pushPart(parsed)
  }

  public async pushPart(parsed: ParsedArchivePart): Promise<ReassemblyProgress> {
    const { header, chunkBytes } = parsed
    const now = Date.now()
    if (!this.pending.has(header.id)) {
      this.pruneStale(now)
    }
    let entry = this.pending.get(header.id)
    if (!entry || entry.header.sha256 !== header.sha256 || entry.header.total !== header.total) {
      entry = { header, parts: new Map(), updatedAt: now }
      this.pending.set(header.id, entry)
    } else {
      entry.updatedAt = now
    }
    entry.parts.set(header.part, chunkBytes)

    const receivedParts = Array.from(entry.parts.keys()).sort((a, b) => a - b)
    if (receivedParts.length < header.total) {
      return {
        id: header.id,
        name: header.name,
        receivedParts,
        total: header.total,
        rawSize: header.rawSize,
        sha256: header.sha256,
        files: header.files,
        mediaCount: header.mediaCount,
        complete: false
      }
    }

    let totalBytes = 0
    for (let i = 1; i <= header.total; i++) {
      const partBytes = entry.parts.get(i)
      if (!partBytes) {
        throw new Error(`Missing archive part ${i}/${header.total}`)
      }
      totalBytes += partBytes.byteLength
    }

    if (totalBytes !== header.rawSize) {
      this.pending.delete(header.id)
      throw new Error(`Reassembled archive size mismatch: expected ${header.rawSize} bytes, got ${totalBytes}`)
    }

    const merged = new Uint8Array(totalBytes)
    let offset = 0
    for (let i = 1; i <= header.total; i++) {
      const partBytes = entry.parts.get(i)!
      merged.set(partBytes, offset)
      offset += partBytes.byteLength
    }

    const actualHash = await sha256Hex(merged)
    this.pending.delete(header.id)
    if (actualHash !== header.sha256) {
      throw new Error(`Reassembled archive SHA-256 mismatch: expected ${header.sha256}, got ${actualHash}`)
    }

    return {
      id: header.id,
      name: header.name,
      receivedParts,
      total: header.total,
      rawSize: header.rawSize,
      sha256: header.sha256,
      files: header.files,
      mediaCount: header.mediaCount,
      complete: true,
      zipBytes: merged
    }
  }

  public getPending(id?: string): ReassemblyProgress | null {
    let entry = id ? this.pending.get(id) : undefined
    if (!entry && !id) {
      for (const candidate of this.pending.values()) {
        if (!entry || candidate.updatedAt >= entry.updatedAt) {
          entry = candidate
        }
      }
    }
    if (!entry) return null
    return {
      id: entry.header.id,
      name: entry.header.name,
      receivedParts: Array.from(entry.parts.keys()).sort((a, b) => a - b),
      total: entry.header.total,
      rawSize: entry.header.rawSize,
      sha256: entry.header.sha256,
      files: entry.header.files,
      mediaCount: entry.header.mediaCount,
      complete: false
    }
  }

  public clear(id?: string): void {
    if (id) this.pending.delete(id)
    else this.pending.clear()
  }

  public snapshot(): ReassemblerSnapshot {
    const entries: ReassemblerSnapshot = []
    for (const entry of this.pending.values()) {
      entries.push({
        header: { ...entry.header },
        parts: Array.from(entry.parts.entries()).map(([partNo, bytes]) => [partNo, new Uint8Array(bytes)]),
        updatedAt: entry.updatedAt
      })
    }
    return entries
  }

  public restore(snapshot: ReassemblerSnapshot): void {
    this.pending.clear()
    for (const entry of snapshot) {
      const parts = new Map<number, Uint8Array>()
      for (const [partNo, bytes] of entry.parts) {
        parts.set(partNo, new Uint8Array(bytes))
      }
      this.pending.set(entry.header.id, {
        header: { ...entry.header },
        parts,
        updatedAt: entry.updatedAt
      })
    }
  }
}
