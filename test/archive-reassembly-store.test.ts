import assert from 'node:assert/strict'
import crypto from 'node:crypto'
import { describe, it } from 'node:test'
import {
  ArchiveReassemblyStore,
  IndexedDbReassemblyBackend,
  MemoryReassemblyBackend,
  type ReassemblyPersistenceBackend,
  type StoredPartRecord,
  type StoredTransferRecord
} from '../browser-extension/src/background/archiveReassemblyStore'
import { encodeArchiveParts } from '../protocol/ts/archiveEnvelope'

function makeNoise(seed: number, len: number): Uint8Array {
  const out = new Uint8Array(len)
  let x = seed >>> 0
  for (let i = 0; i < len; i++) {
    x = (Math.imul(x, 1664525) + 1013904223) >>> 0
    out[i] = (x >>> 24) & 0xff
  }
  return out
}

function sha256HexSync(bytes: Uint8Array): string {
  return crypto.createHash('sha256').update(bytes).digest('hex')
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

/**
 * Wraps MemoryReassemblyBackend with asynchronous macrotask delays so that
 * any unserialized read-modify-write sequence reliably interleaves and races.
 */
class DelayedMemoryReassemblyBackend implements ReassemblyPersistenceBackend {
  public readonly inner = new MemoryReassemblyBackend()
  private failNextGetTransferError: Error | null = null

  public failNextGetTransfer(err: Error): void {
    this.failNextGetTransferError = err
  }

  public async getAllTransfers(): Promise<StoredTransferRecord[]> {
    await delay(3)
    return this.inner.getAllTransfers()
  }

  public async getTransfer(id: string): Promise<StoredTransferRecord | undefined> {
    await delay(4)
    if (this.failNextGetTransferError) {
      const err = this.failNextGetTransferError
      this.failNextGetTransferError = null
      throw err
    }
    return this.inner.getTransfer(id)
  }

  public async putTransferAndPart(transfer: StoredTransferRecord, part: StoredPartRecord): Promise<void> {
    await delay(4)
    await this.inner.putTransferAndPart(transfer, part)
  }

  public async getPartsForTransfer(transferId: string): Promise<StoredPartRecord[]> {
    await delay(3)
    return this.inner.getPartsForTransfer(transferId)
  }

  public async deleteTransfer(id: string): Promise<void> {
    await delay(3)
    await this.inner.deleteTransfer(id)
  }

  public async clearAll(): Promise<void> {
    await delay(3)
    await this.inner.clearAll()
  }
}

interface FakeStoreSchema {
  keyPath: string
  records: Map<string, any>
  indexes: Map<string, string>
}

function cloneRecord<T>(value: T): T {
  if (value instanceof Uint8Array) {
    return new Uint8Array(value) as unknown as T
  }
  if (Array.isArray(value)) {
    return value.map((item) => cloneRecord(item)) as unknown as T
  }
  if (value && typeof value === 'object') {
    const out: Record<string, unknown> = {}
    for (const [k, v] of Object.entries(value)) {
      out[k] = cloneRecord(v)
    }
    return out as T
  }
  return value
}

/**
 * Lightweight async in-memory IndexedDB shim for Node tests, exercising the
 * real IndexedDbReassemblyBackend implementation without external dependencies.
 */
function createAsyncIndexedDbShim(): {
  indexedDB: IDBFactory
  IDBKeyRange: typeof IDBKeyRange
  getStoreCounts: () => { transfers: number; parts: number }
} {
  const databases = new Map<string, Map<string, FakeStoreSchema>>()

  class FakeKeyRange {
    public readonly value: unknown
    constructor(value: unknown) {
      this.value = value
    }
    public static only(value: unknown): FakeKeyRange {
      return new FakeKeyRange(value)
    }
  }

  function makeRequest<T>(executor: () => T, onDone?: () => void): IDBRequest<T> {
    const req: any = {
      result: undefined,
      error: null,
      onsuccess: null,
      onerror: null
    }
    setTimeout(() => {
      try {
        req.result = executor()
        req.onsuccess?.({ target: req })
      } catch (err) {
        req.error = err instanceof Error ? err : new Error(String(err))
        req.onerror?.({ target: req })
      } finally {
        onDone?.()
      }
    }, 2)
    return req as IDBRequest<T>
  }

  function createObjectStoreHandle(schema: FakeStoreSchema, trackPending: () => () => void): IDBObjectStore {
    const storeHandle: any = {
      createIndex(name: string, keyPath: string) {
        schema.indexes.set(name, keyPath)
        return {}
      },
      getAll() {
        const done = trackPending()
        return makeRequest(() => Array.from(schema.records.values()).map((r) => cloneRecord(r)), done)
      },
      get(key: string) {
        const done = trackPending()
        return makeRequest(() => {
          const found = schema.records.get(key)
          return found === undefined ? undefined : cloneRecord(found)
        }, done)
      },
      put(value: any) {
        const done = trackPending()
        return makeRequest(() => {
          const key = String(value[schema.keyPath])
          schema.records.set(key, cloneRecord(value))
          return key
        }, done)
      },
      delete(key: string) {
        const done = trackPending()
        return makeRequest(() => {
          schema.records.delete(String(key))
          return undefined
        }, done)
      },
      clear() {
        const done = trackPending()
        return makeRequest(() => {
          schema.records.clear()
          return undefined
        }, done)
      },
      index(indexName: string) {
        const indexKeyPath = schema.indexes.get(indexName)
        if (!indexKeyPath) {
          throw new Error(`Unknown index: ${indexName}`)
        }
        const matchRecords = (range?: FakeKeyRange) => {
          const matched: Array<[string, any]> = []
          for (const [k, v] of schema.records.entries()) {
            if (!range || v[indexKeyPath] === range.value) {
              matched.push([k, v])
            }
          }
          return matched
        }
        return {
          getAll(range?: FakeKeyRange) {
            const done = trackPending()
            return makeRequest(() => matchRecords(range).map(([, v]) => cloneRecord(v)), done)
          },
          getAllKeys(range?: FakeKeyRange) {
            const done = trackPending()
            return makeRequest(() => matchRecords(range).map(([k]) => k), done)
          }
        }
      }
    }
    return storeHandle as IDBObjectStore
  }

  const fakeIndexedDB: any = {
    open(name: string) {
      const req: any = {
        result: null,
        error: null,
        onupgradeneeded: null,
        onsuccess: null,
        onerror: null
      }
      setTimeout(() => {
        let stores = databases.get(name)
        const isNew = !stores
        if (!stores) {
          stores = new Map<string, FakeStoreSchema>()
          databases.set(name, stores)
        }
        const dbStores = stores
        const db: any = {
          onclose: null,
          objectStoreNames: {
            contains(storeName: string) {
              return dbStores.has(storeName)
            }
          },
          createObjectStore(storeName: string, options: { keyPath: string }) {
            const schema: FakeStoreSchema = {
              keyPath: options.keyPath,
              records: new Map(),
              indexes: new Map()
            }
            dbStores.set(storeName, schema)
            return createObjectStoreHandle(schema, () => () => {})
          },
          transaction(_storeNames: string | string[]) {
            let pendingCount = 0
            let completed = false
            const tx: any = {
              oncomplete: null,
              onerror: null,
              onabort: null,
              error: null,
              objectStore(storeName: string) {
                const schema = dbStores.get(storeName)
                if (!schema) throw new Error(`Missing object store: ${storeName}`)
                return createObjectStoreHandle(schema, () => {
                  pendingCount += 1
                  return () => {
                    pendingCount -= 1
                    if (pendingCount === 0 && !completed) {
                      setTimeout(() => {
                        if (pendingCount === 0 && !completed) {
                          completed = true
                          tx.oncomplete?.({ target: tx })
                        }
                      }, 1)
                    }
                  }
                })
              }
            }
            return tx as IDBTransaction
          }
        }

        req.result = db
        if (isNew) {
          req.onupgradeneeded?.({ target: req })
        }
        req.onsuccess?.({ target: req })
      }, 2)
      return req as IDBOpenDBRequest
    }
  }

  return {
    indexedDB: fakeIndexedDB as IDBFactory,
    IDBKeyRange: FakeKeyRange as unknown as typeof IDBKeyRange,
    getStoreCounts: () => {
      const db = databases.get('cliprelay_archive_reassembly_v1')
      return {
        transfers: db?.get('transfers')?.records.size ?? 0,
        parts: db?.get('parts')?.records.size ?? 0
      }
    }
  }
}

interface BackendFixture {
  label: string
  setup: () => {
    store: ArchiveReassemblyStore
    backend: ReassemblyPersistenceBackend
    getCounts: () => Promise<{ transfers: number; parts: number }>
    cleanup: () => void
  }
}

const fixtures: BackendFixture[] = [
  {
    label: 'MemoryReassemblyBackend (delayed)',
    setup: () => {
      const backend = new DelayedMemoryReassemblyBackend()
      const store = new ArchiveReassemblyStore(backend)
      return {
        store,
        backend,
        getCounts: async () => ({
          transfers: backend.inner.getTransferCount(),
          parts: backend.inner.getPartCount()
        }),
        cleanup: () => {}
      }
    }
  },
  {
    label: 'IndexedDbReassemblyBackend (async shim)',
    setup: () => {
      const prevIndexedDB = (globalThis as any).indexedDB
      const prevKeyRange = (globalThis as any).IDBKeyRange
      const shim = createAsyncIndexedDbShim()
      ;(globalThis as any).indexedDB = shim.indexedDB
      ;(globalThis as any).IDBKeyRange = shim.IDBKeyRange
      const backend = new IndexedDbReassemblyBackend()
      const store = new ArchiveReassemblyStore(backend)
      return {
        store,
        backend,
        getCounts: async () => shim.getStoreCounts(),
        cleanup: () => {
          ;(globalThis as any).indexedDB = prevIndexedDB
          ;(globalThis as any).IDBKeyRange = prevKeyRange
        }
      }
    }
  }
]

describe('ArchiveReassemblyStore Concurrency Serialization', () => {
  for (const fixture of fixtures) {
    describe(fixture.label, () => {
      it('serializes concurrent 2-part submissions via Promise.all without losing receivedParts', async () => {
        const ctx = fixture.setup()
        try {
          const raw = makeNoise(101, 90 * 1024)
          const { parts } = await encodeArchiveParts(raw, { name: 'two-part.zip', partRawBytes: 64 * 1024 })
          assert.equal(parts.length, 2)

          const t0 = 1_700_000_000_000
          const [res1, res2] = await Promise.all([
            ctx.store.pushText(parts[0], { intent: 'quick_inject', tabId: 12, now: t0 }),
            ctx.store.pushText(parts[1], { now: t0 + 1 })
          ])

          assert.equal(res1.complete, false)
          assert.deepEqual(res1.summary.receivedParts, [1])
          assert.equal(res1.summary.intent, 'quick_inject')

          assert.equal(res2.complete, true)
          assert.deepEqual(res2.summary.receivedParts, [1, 2])
          assert.equal(res2.summary.intent, 'quick_inject')
          assert.equal(res2.summary.tabId, 12)
          assert.ok(res2.zipBytes)
          assert.equal(sha256HexSync(res2.zipBytes), sha256HexSync(raw))

          const counts = await ctx.getCounts()
          assert.deepEqual(counts, { transfers: 0, parts: 0 })
        } finally {
          ctx.cleanup()
        }
      })

      it('serializes N concurrent parts in scrambled order to produce exactly one complete result and clean up storage', async () => {
        const ctx = fixture.setup()
        try {
          const raw = makeNoise(202, 340 * 1024)
          const { parts } = await encodeArchiveParts(raw, { name: 'six-part.zip', partRawBytes: 64 * 1024 })
          assert.equal(parts.length, 6)

          const scrambledOrder = [3, 0, 5, 1, 4, 2]
          const t0 = 1_700_000_100_000
          const results = await Promise.all(
            scrambledOrder.map((partIdx, callIdx) =>
              ctx.store.pushText(parts[partIdx], { intent: 'workbench_load', now: t0 + callIdx })
            )
          )

          const completed = results.filter((r) => r.complete)
          const incomplete = results.filter((r) => !r.complete)

          assert.equal(completed.length, 1)
          assert.equal(incomplete.length, parts.length - 1)
          assert.equal(results[results.length - 1].complete, true)
          assert.deepEqual(completed[0].summary.receivedParts, [1, 2, 3, 4, 5, 6])
          assert.ok(completed[0].zipBytes)
          assert.equal(sha256HexSync(completed[0].zipBytes), sha256HexSync(raw))

          // Each queued step should observe strictly growing receivedParts count
          for (let i = 0; i < results.length; i++) {
            assert.equal(results[i].summary.receivedParts.length, i + 1)
          }

          const counts = await ctx.getCounts()
          assert.deepEqual(counts, { transfers: 0, parts: 0 })
          assert.equal(await ctx.store.getPending(undefined, t0 + 100), null)
        } finally {
          ctx.cleanup()
        }
      })

      it('releases the queue after a failing pushPart (SHA-256 mismatch or invalid part) without deadlocking later calls', async () => {
        const ctx = fixture.setup()
        try {
          const rawBad = makeNoise(303, 90 * 1024)
          const bad = await encodeArchiveParts(rawBad, { name: 'bad.zip', partRawBytes: 64 * 1024 })
          assert.equal(bad.parts.length, 2)

          const lines = bad.parts[1].split('\n')
          const flipped = lines[2][0] === 'A' ? 'B' : 'A'
          const tamperedPart2 = [lines[0], lines[1], `${flipped}${lines[2].slice(1)}`, lines[3]].join('\n')

          const rawGood = makeNoise(404, 90 * 1024)
          const good = await encodeArchiveParts(rawGood, { name: 'good.zip', partRawBytes: 64 * 1024 })
          assert.equal(good.parts.length, 2)

          const t0 = 1_700_000_200_000
          const settled = await Promise.allSettled([
            ctx.store.pushText(bad.parts[0], { intent: 'workbench_load', now: t0 }),
            ctx.store.pushText(tamperedPart2, { now: t0 + 1 }),
            ctx.store.pushText('NOT_A_VALID_ARCHIVE_PART', { now: t0 + 2 }),
            ctx.store.pushText(good.parts[0], { intent: 'quick_inject', now: t0 + 3 }),
            ctx.store.pushText(good.parts[1], { now: t0 + 4 })
          ])

          assert.equal(settled[0].status, 'fulfilled')
          assert.equal(settled[1].status, 'rejected')
          assert.match(String(settled[1].reason), /SHA-256 mismatch/)
          assert.equal(settled[2].status, 'rejected')
          assert.equal(settled[3].status, 'fulfilled')
          assert.equal(settled[4].status, 'fulfilled')

          assert.equal(settled[4].value.complete, true)
          assert.ok(settled[4].value.zipBytes)
          assert.equal(sha256HexSync(settled[4].value.zipBytes), sha256HexSync(rawGood))

          const counts = await ctx.getCounts()
          assert.deepEqual(counts, { transfers: 0, parts: 0 })
        } finally {
          ctx.cleanup()
        }
      })

      it('serializes concurrent pushPart, getPending, and clear calls without throwing Missing archive part', async () => {
        const ctx = fixture.setup()
        try {
          const raw = makeNoise(505, 130 * 1024)
          const { parts } = await encodeArchiveParts(raw, { name: 'interleaved.zip', partRawBytes: 64 * 1024 })
          assert.equal(parts.length, 3)

          const t0 = 1_700_000_300_000
          const [p1, pendingMid, p2, cleared, pendingAfterClear, p3] = await Promise.all([
            ctx.store.pushText(parts[0], { intent: 'quick_inject', now: t0 }),
            ctx.store.getPending(undefined, t0 + 1),
            ctx.store.pushText(parts[1], { now: t0 + 2 }),
            ctx.store.clear(),
            ctx.store.getPending(undefined, t0 + 3),
            ctx.store.pushText(parts[2], { now: t0 + 4 })
          ])

          assert.equal(p1.complete, false)
          assert.deepEqual(p1.summary.receivedParts, [1])
          assert.ok(pendingMid)
          assert.deepEqual(pendingMid.receivedParts, [1])

          assert.equal(p2.complete, false)
          assert.deepEqual(p2.summary.receivedParts, [1, 2])

          assert.equal(cleared, undefined)
          assert.equal(pendingAfterClear, null)

          // Because clear() ran strictly before p3, p3 starts cleanly as a new partial transfer rather than throwing Missing archive part
          assert.equal(p3.complete, false)
          assert.deepEqual(p3.summary.receivedParts, [3])

          // Completing the transfer with parts 1 and 2 after clear still succeeds cleanly
          const [r1, r2] = await Promise.all([
            ctx.store.pushText(parts[0], { now: t0 + 5 }),
            ctx.store.pushText(parts[1], { now: t0 + 6 })
          ])
          assert.equal(r1.complete, false)
          assert.equal(r2.complete, true)
          assert.ok(r2.zipBytes)
          assert.equal(sha256HexSync(r2.zipBytes), sha256HexSync(raw))
        } finally {
          ctx.cleanup()
        }
      })

      it('handles a concurrent duplicate part arriving after completion without crashing earlier callers', async () => {
        const ctx = fixture.setup()
        try {
          const raw = makeNoise(606, 90 * 1024)
          const { parts } = await encodeArchiveParts(raw, { name: 'dup-after-complete.zip', partRawBytes: 64 * 1024 })
          assert.equal(parts.length, 2)

          const t0 = 1_700_000_400_000
          const [r1, r2, rDup] = await Promise.all([
            ctx.store.pushText(parts[0], { intent: 'quick_inject', now: t0 }),
            ctx.store.pushText(parts[1], { now: t0 + 1 }),
            ctx.store.pushText(parts[1], { now: t0 + 2 })
          ])

          assert.equal(r1.complete, false)
          assert.deepEqual(r1.summary.receivedParts, [1])

          assert.equal(r2.complete, true)
          assert.deepEqual(r2.summary.receivedParts, [1, 2])
          assert.ok(r2.zipBytes)
          assert.equal(sha256HexSync(r2.zipBytes), sha256HexSync(raw))

          // Trailing duplicate part after completion & deletion is stored cleanly as a new partial transfer
          assert.equal(rDup.complete, false)
          assert.deepEqual(rDup.summary.receivedParts, [2])
          const counts = await ctx.getCounts()
          assert.deepEqual(counts, { transfers: 1, parts: 1 })
        } finally {
          ctx.cleanup()
        }
      })
    })
  }

  it('recovers the queue after an unexpected persistence backend error', async () => {
    const backend = new DelayedMemoryReassemblyBackend()
    const store = new ArchiveReassemblyStore(backend)
    const raw = makeNoise(707, 90 * 1024)
    const { parts } = await encodeArchiveParts(raw, { name: 'backend-err.zip', partRawBytes: 64 * 1024 })

    backend.failNextGetTransfer(new Error('Simulated IndexedDB transient failure'))

    const t0 = 1_700_000_500_000
    const [first, second, third] = await Promise.allSettled([
      store.pushText(parts[0], { now: t0 }),
      store.pushText(parts[0], { now: t0 + 1 }),
      store.pushText(parts[1], { now: t0 + 2 })
    ])

    assert.equal(first.status, 'rejected')
    assert.match(String(first.reason), /Simulated IndexedDB transient failure/)
    assert.equal(second.status, 'fulfilled')
    assert.equal(second.value.complete, false)
    assert.equal(third.status, 'fulfilled')
    assert.equal(third.value.complete, true)
    assert.ok(third.value.zipBytes)
    assert.equal(sha256HexSync(third.value.zipBytes), sha256HexSync(raw))
  })
})
