import {
  type ArchiveEnvelopeHeader,
  MAX_PENDING_TRANSFERS,
  type ParsedArchivePart,
  PENDING_TRANSFER_TTL_MS,
  parseArchivePart,
  sha256Hex
} from '../../../protocol/ts/archiveEnvelope'
import type { ArchiveTransferIntent, PendingArchiveSummary } from '../shared/messages'
import type { RestoreMode } from '../shared/settings'

const DB_NAME = 'cliprelay_archive_reassembly_v1'
const DB_VERSION = 1
const STORE_TRANSFERS = 'transfers'
const STORE_PARTS = 'parts'
const INDEX_PARTS_BY_TRANSFER = 'byTransferId'

export interface StoredTransferRecord {
  id: string
  header: ArchiveEnvelopeHeader
  receivedParts: number[]
  updatedAt: number
  intent: ArchiveTransferIntent
  restoreMode?: RestoreMode
  customName?: string
  tabId?: number
}

export interface StoredPartRecord {
  key: string
  transferId: string
  part: number
  bytes: Uint8Array
}

export interface ReassemblyPersistenceBackend {
  getAllTransfers(): Promise<StoredTransferRecord[]>
  getTransfer(id: string): Promise<StoredTransferRecord | undefined>
  putTransferAndPart(transfer: StoredTransferRecord, part: StoredPartRecord): Promise<void>
  getPartsForTransfer(transferId: string): Promise<StoredPartRecord[]>
  deleteTransfer(id: string): Promise<void>
  clearAll(): Promise<void>
}

export interface PushArchivePartOptions {
  intent?: ArchiveTransferIntent
  restoreMode?: RestoreMode
  customName?: string
  tabId?: number
  now?: number
}

export interface BackgroundReassemblyResult {
  summary: PendingArchiveSummary
  complete: boolean
  zipBytes?: Uint8Array
}

function makePartKey(transferId: string, part: number): string {
  return `${transferId}:${part}`
}

function toSummary(record: StoredTransferRecord): PendingArchiveSummary {
  return {
    id: record.header.id,
    name: record.header.name,
    receivedParts: [...record.receivedParts].sort((a, b) => a - b),
    total: record.header.total,
    rawSize: record.header.rawSize,
    sha256: record.header.sha256,
    files: record.header.files,
    mediaCount: record.header.mediaCount,
    updatedAt: record.updatedAt,
    intent: record.intent,
    restoreMode: record.restoreMode,
    customName: record.customName,
    tabId: record.tabId
  }
}

function requestToPromise<T>(req: IDBRequest<T>): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    req.onsuccess = () => resolve(req.result)
    req.onerror = () => reject(req.error ?? new Error('IndexedDB request failed'))
  })
}

function txDone(tx: IDBTransaction): Promise<void> {
  return new Promise<void>((resolve, reject) => {
    tx.oncomplete = () => resolve()
    tx.onerror = () => reject(tx.error ?? new Error('IndexedDB transaction failed'))
    tx.onabort = () => reject(tx.error ?? new Error('IndexedDB transaction aborted'))
  })
}

export class IndexedDbReassemblyBackend implements ReassemblyPersistenceBackend {
  private dbPromise: Promise<IDBDatabase> | null = null

  private openDb(): Promise<IDBDatabase> {
    if (this.dbPromise) return this.dbPromise
    if (typeof indexedDB === 'undefined') {
      return Promise.reject(new Error('IndexedDB is unavailable in this environment'))
    }
    this.dbPromise = new Promise<IDBDatabase>((resolve, reject) => {
      const req = indexedDB.open(DB_NAME, DB_VERSION)
      req.onupgradeneeded = () => {
        const db = req.result
        if (!db.objectStoreNames.contains(STORE_TRANSFERS)) {
          db.createObjectStore(STORE_TRANSFERS, { keyPath: 'id' })
        }
        if (!db.objectStoreNames.contains(STORE_PARTS)) {
          const partStore = db.createObjectStore(STORE_PARTS, { keyPath: 'key' })
          partStore.createIndex(INDEX_PARTS_BY_TRANSFER, 'transferId', { unique: false })
        }
      }
      req.onsuccess = () => {
        const db = req.result
        db.onclose = () => {
          this.dbPromise = null
        }
        resolve(db)
      }
      req.onerror = () => {
        this.dbPromise = null
        reject(req.error ?? new Error('Failed to open IndexedDB'))
      }
    })
    return this.dbPromise
  }

  public async getAllTransfers(): Promise<StoredTransferRecord[]> {
    const db = await this.openDb()
    const tx = db.transaction(STORE_TRANSFERS, 'readonly')
    const store = tx.objectStore(STORE_TRANSFERS)
    return await requestToPromise(store.getAll() as IDBRequest<StoredTransferRecord[]>)
  }

  public async getTransfer(id: string): Promise<StoredTransferRecord | undefined> {
    const db = await this.openDb()
    const tx = db.transaction(STORE_TRANSFERS, 'readonly')
    const store = tx.objectStore(STORE_TRANSFERS)
    return await requestToPromise(store.get(id) as IDBRequest<StoredTransferRecord | undefined>)
  }

  public async putTransferAndPart(transfer: StoredTransferRecord, part: StoredPartRecord): Promise<void> {
    const db = await this.openDb()
    const tx = db.transaction([STORE_TRANSFERS, STORE_PARTS], 'readwrite')
    tx.objectStore(STORE_TRANSFERS).put(transfer)
    tx.objectStore(STORE_PARTS).put(part)
    await txDone(tx)
  }

  public async getPartsForTransfer(transferId: string): Promise<StoredPartRecord[]> {
    const db = await this.openDb()
    const tx = db.transaction(STORE_PARTS, 'readonly')
    const index = tx.objectStore(STORE_PARTS).index(INDEX_PARTS_BY_TRANSFER)
    const rows = await requestToPromise(index.getAll(IDBKeyRange.only(transferId)) as IDBRequest<StoredPartRecord[]>)
    return rows.map((row) => ({
      ...row,
      bytes: row.bytes instanceof Uint8Array ? row.bytes : new Uint8Array(row.bytes)
    }))
  }

  public async deleteTransfer(id: string): Promise<void> {
    const db = await this.openDb()
    const tx = db.transaction([STORE_TRANSFERS, STORE_PARTS], 'readwrite')
    tx.objectStore(STORE_TRANSFERS).delete(id)
    const partStore = tx.objectStore(STORE_PARTS)
    const index = partStore.index(INDEX_PARTS_BY_TRANSFER)
    const keys = await requestToPromise(index.getAllKeys(IDBKeyRange.only(id)))
    for (const key of keys) {
      partStore.delete(key)
    }
    await txDone(tx)
  }

  public async clearAll(): Promise<void> {
    const db = await this.openDb()
    const tx = db.transaction([STORE_TRANSFERS, STORE_PARTS], 'readwrite')
    tx.objectStore(STORE_TRANSFERS).clear()
    tx.objectStore(STORE_PARTS).clear()
    await txDone(tx)
  }
}

export class MemoryReassemblyBackend implements ReassemblyPersistenceBackend {
  private readonly transfers = new Map<string, StoredTransferRecord>()
  private readonly parts = new Map<string, StoredPartRecord>()

  public async getAllTransfers(): Promise<StoredTransferRecord[]> {
    return Array.from(this.transfers.values()).map((t) => ({
      ...t,
      header: { ...t.header },
      receivedParts: [...t.receivedParts]
    }))
  }

  public async getTransfer(id: string): Promise<StoredTransferRecord | undefined> {
    const t = this.transfers.get(id)
    if (!t) return undefined
    return { ...t, header: { ...t.header }, receivedParts: [...t.receivedParts] }
  }

  public async putTransferAndPart(transfer: StoredTransferRecord, part: StoredPartRecord): Promise<void> {
    this.transfers.set(transfer.id, {
      ...transfer,
      header: { ...transfer.header },
      receivedParts: [...transfer.receivedParts]
    })
    this.parts.set(part.key, {
      ...part,
      bytes: new Uint8Array(part.bytes)
    })
  }

  public async getPartsForTransfer(transferId: string): Promise<StoredPartRecord[]> {
    const out: StoredPartRecord[] = []
    for (const p of this.parts.values()) {
      if (p.transferId === transferId) {
        out.push({ ...p, bytes: new Uint8Array(p.bytes) })
      }
    }
    return out
  }

  public async deleteTransfer(id: string): Promise<void> {
    this.transfers.delete(id)
    for (const [key, part] of this.parts) {
      if (part.transferId === id) this.parts.delete(key)
    }
  }

  public async clearAll(): Promise<void> {
    this.transfers.clear()
    this.parts.clear()
  }

  public getPartCount(): number {
    return this.parts.size
  }

  public getTransferCount(): number {
    return this.transfers.size
  }
}

export class ArchiveReassemblyStore {
  private readonly backend: ReassemblyPersistenceBackend
  private queueTail: Promise<void> = Promise.resolve()

  constructor(backend: ReassemblyPersistenceBackend = new IndexedDbReassemblyBackend()) {
    this.backend = backend
  }

  private enqueue<T>(operation: () => Promise<T>): Promise<T> {
    const previous = this.queueTail
    let release!: () => void
    this.queueTail = new Promise<void>((resolve) => {
      release = resolve
    })

    return previous.then(async () => {
      try {
        return await operation()
      } finally {
        release()
      }
    })
  }

  private async pruneStale(now: number, reserveSlotForNewTransfer: boolean): Promise<void> {
    const all = await this.backend.getAllTransfers()
    const active: StoredTransferRecord[] = []
    for (const entry of all) {
      if (now - entry.updatedAt >= PENDING_TRANSFER_TTL_MS) {
        await this.backend.deleteTransfer(entry.id)
      } else {
        active.push(entry)
      }
    }

    const maxAllowed = reserveSlotForNewTransfer ? MAX_PENDING_TRANSFERS - 1 : MAX_PENDING_TRANSFERS
    if (active.length > maxAllowed) {
      active.sort((a, b) => a.updatedAt - b.updatedAt)
      const evictCount = active.length - maxAllowed
      for (let i = 0; i < evictCount; i++) {
        await this.backend.deleteTransfer(active[i].id)
      }
    }
  }

  public async pushText(text: string, options: PushArchivePartOptions = {}): Promise<BackgroundReassemblyResult> {
    const parsed = parseArchivePart(text)
    return this.pushPart(parsed, options)
  }

  public pushPart(
    parsed: ParsedArchivePart,
    options: PushArchivePartOptions = {}
  ): Promise<BackgroundReassemblyResult> {
    return this.enqueue(() => this.pushPartLocked(parsed, options))
  }

  private async pushPartLocked(
    parsed: ParsedArchivePart,
    options: PushArchivePartOptions = {}
  ): Promise<BackgroundReassemblyResult> {
    const { header, chunkBytes } = parsed
    const now = options.now ?? Date.now()

    let existing = await this.backend.getTransfer(header.id)
    if (existing && now - existing.updatedAt >= PENDING_TRANSFER_TTL_MS) {
      await this.backend.deleteTransfer(header.id)
      existing = undefined
    }

    if (!existing) {
      await this.pruneStale(now, true)
    } else if (existing.header.sha256 !== header.sha256 || existing.header.total !== header.total) {
      await this.backend.deleteTransfer(header.id)
      existing = undefined
    }

    const receivedSet = new Set<number>(existing?.receivedParts ?? [])
    receivedSet.add(header.part)
    const receivedParts = Array.from(receivedSet).sort((a, b) => a - b)

    const resolvedIntent: ArchiveTransferIntent = options.intent ?? existing?.intent ?? 'quick_inject'
    const resolvedRestoreMode: RestoreMode | undefined = options.restoreMode ?? existing?.restoreMode
    const resolvedCustomName: string | undefined =
      options.customName !== undefined ? options.customName : existing?.customName
    const resolvedTabId: number | undefined = options.tabId ?? existing?.tabId

    const record: StoredTransferRecord = {
      id: header.id,
      header,
      receivedParts,
      updatedAt: now,
      intent: resolvedIntent,
      restoreMode: resolvedRestoreMode,
      customName: resolvedCustomName,
      tabId: resolvedTabId
    }

    await this.backend.putTransferAndPart(record, {
      key: makePartKey(header.id, header.part),
      transferId: header.id,
      part: header.part,
      bytes: chunkBytes
    })

    const summary = toSummary(record)
    if (receivedParts.length < header.total) {
      return {
        summary,
        complete: false
      }
    }

    const storedParts = await this.backend.getPartsForTransfer(header.id)
    const partMap = new Map<number, Uint8Array>()
    for (const p of storedParts) {
      partMap.set(p.part, p.bytes)
    }

    let totalBytes = 0
    for (let i = 1; i <= header.total; i++) {
      const partBytes = partMap.get(i)
      if (!partBytes) {
        await this.backend.deleteTransfer(header.id)
        throw new Error(`Missing archive part ${i}/${header.total}`)
      }
      totalBytes += partBytes.byteLength
    }

    if (totalBytes !== header.rawSize) {
      await this.backend.deleteTransfer(header.id)
      throw new Error(`Reassembled archive size mismatch: expected ${header.rawSize} bytes, got ${totalBytes}`)
    }

    const merged = new Uint8Array(totalBytes)
    let offset = 0
    for (let i = 1; i <= header.total; i++) {
      const partBytes = partMap.get(i)!
      merged.set(partBytes, offset)
      offset += partBytes.byteLength
    }

    const actualHash = await sha256Hex(merged)
    await this.backend.deleteTransfer(header.id)
    if (actualHash !== header.sha256) {
      throw new Error(`Reassembled archive SHA-256 mismatch: expected ${header.sha256}, got ${actualHash}`)
    }

    return {
      summary,
      complete: true,
      zipBytes: merged
    }
  }

  public getPending(id?: string, now?: number): Promise<PendingArchiveSummary | null> {
    return this.enqueue(async () => {
      const effectiveNow = now ?? Date.now()
      await this.pruneStale(effectiveNow, false)
      if (id) {
        const entry = await this.backend.getTransfer(id)
        return entry ? toSummary(entry) : null
      }
      const all = await this.backend.getAllTransfers()
      if (all.length === 0) return null
      let latest = all[0]
      for (const candidate of all) {
        if (candidate.updatedAt >= latest.updatedAt) {
          latest = candidate
        }
      }
      return toSummary(latest)
    })
  }

  public clear(id?: string): Promise<void> {
    return this.enqueue(async () => {
      if (id) {
        await this.backend.deleteTransfer(id)
      } else {
        await this.backend.clearAll()
      }
    })
  }
}
