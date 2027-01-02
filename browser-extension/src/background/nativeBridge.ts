import { base64ToBytes, sha256Hex } from '../../../protocol/ts/archiveEnvelope'
import { classifyNativeBridgeError } from '../shared/bridgeCopy'
import { getExtApi } from '../shared/browserApi'
import type { NativeBridgeErrorCode, NativeBridgeStatus, NativeDbItemSummary, NativeDbStats } from '../shared/messages'
import type { RestoreMode } from '../shared/settings'

export const NATIVE_HOST_NAME = 'io.cliprelay.reader'
export const NATIVE_LIST_PAGE_LIMIT = 500
export const NATIVE_SIDEPANEL_PAGE_LIMIT = 50
export const NATIVE_MAX_LIST_PAGES = 200

export interface NativeListPageOptions {
  kind?: string
  query?: string
  offset?: number
  limit?: number
  includeStats?: boolean
}

export interface NativeListPageResult {
  dbPath: string
  items: NativeDbItemSummary[]
  stats?: NativeDbStats
  totalMatched: number
  hasMore: boolean
  nextOffset: number
}

export interface NativeExportHeader {
  transferId: string
  archiveName: string
  isPlainText: boolean
  totalBytes: number
  totalChunks: number
  sha256: string
  fileCount: number
  mediaCount: number
  restoreMode?: RestoreMode | string | null
}

export interface NativePortLike {
  postMessage: (msg: unknown) => void
  disconnect?: () => void
  onMessage: { addListener: (cb: (msg: any) => void) => void }
  onDisconnect: { addListener: (cb: () => void) => void }
}

interface PendingChunkTransfer {
  header: NativeExportHeader
  chunks: (Uint8Array | undefined)[]
  receivedCount: number
}

interface PendingRpc {
  resolve: (value: any) => void
  reject: (err: Error) => void
  timer: ReturnType<typeof setTimeout>
}

type SettledExportResult =
  { ok: true; value: { header: NativeExportHeader; bytes: Uint8Array } } | { ok: false; error: Error }

interface ActiveExportTransfer {
  transferId: string | null
  finishPromise: Promise<SettledExportResult> | null
  settled: SettledExportResult | null
}

export interface NativeBridgeCallbacks {
  onDbChanged?: (dbPath: string, revision: number) => void
  onPushPayload?: (header: NativeExportHeader, bytes: Uint8Array) => Promise<{ ok: boolean; summary: string }>
  onPushError?: (transferId: string, error: string) => void
}

/**
 * Reassembles 512 KiB Base64 chunks received from `clip-relay-reader.exe` over Native Messaging
 * and verifies SHA-256 integrity before handing off bytes to the injector or workbench.
 */
export class NativeChunkAssembler {
  private readonly transfers = new Map<string, PendingChunkTransfer>()

  start(header: NativeExportHeader): void {
    const total = Math.max(1, header.totalChunks)
    this.transfers.set(header.transferId, {
      header,
      chunks: new Array<Uint8Array | undefined>(total),
      receivedCount: 0
    })
  }

  pushChunk(transferId: string, chunkIndex: number, dataBase64: string): void {
    const tx = this.transfers.get(transferId)
    if (!tx) return
    if (chunkIndex < 0 || chunkIndex >= tx.chunks.length) {
      throw new Error(`分片索引越界: ${chunkIndex}/${tx.chunks.length}`)
    }
    const bytes = dataBase64.length > 0 ? base64ToBytes(dataBase64) : new Uint8Array(0)
    if (tx.chunks[chunkIndex] === undefined) {
      tx.receivedCount += 1
    }
    tx.chunks[chunkIndex] = bytes
  }

  async finish(transferId: string): Promise<{ header: NativeExportHeader; bytes: Uint8Array }> {
    const tx = this.transfers.get(transferId)
    this.transfers.delete(transferId)
    if (!tx) {
      throw new Error(`未找到分片传输上下文: ${transferId}`)
    }
    if (tx.receivedCount !== tx.chunks.length) {
      throw new Error(`分片不完整: 已收 ${tx.receivedCount}/${tx.chunks.length}`)
    }

    let totalLen = 0
    for (const part of tx.chunks) {
      totalLen += part ? part.byteLength : 0
    }
    const merged = new Uint8Array(totalLen)
    let offset = 0
    for (const part of tx.chunks) {
      if (!part) continue
      merged.set(part, offset)
      offset += part.byteLength
    }

    if (merged.byteLength !== tx.header.totalBytes) {
      throw new Error(`传输字节长度不一致: 期望 ${tx.header.totalBytes}, 实际 ${merged.byteLength}`)
    }
    const actualSha = await sha256Hex(merged)
    if (actualSha !== tx.header.sha256.toLowerCase()) {
      throw new Error(`SHA-256 校验失败: 期望 ${tx.header.sha256}, 实际 ${actualSha}`)
    }
    return { header: tx.header, bytes: merged }
  }

  abort(transferId: string): void {
    this.transfers.delete(transferId)
  }

  clear(): void {
    this.transfers.clear()
  }
}

export class NativeReaderBridge {
  private port: NativePortLike | null = null
  private lastError: string | null = null
  private lastErrorCode: NativeBridgeErrorCode | null = null
  private lastDiagnosticDetail: string | null = null
  private reqSeq = 0
  private readonly pendingRpcs = new Map<string, PendingRpc>()
  private readonly exportAssembler = new NativeChunkAssembler()
  private readonly pushAssembler = new NativeChunkAssembler()
  private readonly activeExports = new Map<string, ActiveExportTransfer>()
  private readonly connectFn: (hostName: string) => NativePortLike
  private readonly getLastRuntimeError: () => string | undefined
  private readonly callbacks: NativeBridgeCallbacks

  constructor(
    callbacks: NativeBridgeCallbacks = {},
    deps?: {
      connectNative?: (hostName: string) => NativePortLike
      getLastRuntimeError?: () => string | undefined
    }
  ) {
    this.callbacks = callbacks
    this.connectFn =
      deps?.connectNative ??
      ((hostName: string) => {
        const runtime = getExtApi()?.runtime
        if (!runtime?.connectNative) {
          throw new Error('Browser runtime does not support connectNative.')
        }
        return runtime.connectNative(hostName)
      })
    this.getLastRuntimeError = deps?.getLastRuntimeError ?? (() => getExtApi()?.runtime?.lastError?.message)
  }

  private ensurePort(): NativePortLike {
    if (this.port) return this.port
    this.lastError = null
    this.lastErrorCode = null
    this.lastDiagnosticDetail = null
    const port = this.connectFn(NATIVE_HOST_NAME)
    this.port = port

    port.onMessage.addListener((msg: any) => {
      void this.handleMessage(msg)
    })

    port.onDisconnect.addListener(() => {
      const runtimeErr = this.getLastRuntimeError()
      const classified = classifyNativeBridgeError(runtimeErr)
      this.lastErrorCode = classified.errorCode
      this.lastDiagnosticDetail = classified.diagnosticDetail
      this.lastError = runtimeErr || 'Desktop companion host disconnected.'
      this.port = null
      this.exportAssembler.clear()
      this.pushAssembler.clear()
      this.activeExports.clear()
      for (const [, pending] of this.pendingRpcs) {
        clearTimeout(pending.timer)
        pending.reject(new Error(this.lastError))
      }
      this.pendingRpcs.clear()
    })

    return port
  }

  private nextRequestId(): string {
    return `nr_${Date.now()}_${++this.reqSeq}`
  }

  private findActiveExport(msgId: unknown, transferId: string | null): ActiveExportTransfer | null {
    if (typeof msgId === 'string') {
      const byMsgId = this.activeExports.get(msgId)
      if (byMsgId) return byMsgId
    }
    if (transferId) {
      const byTransferId = this.activeExports.get(transferId)
      if (byTransferId) return byTransferId
      for (const active of this.activeExports.values()) {
        if (active.transferId === transferId) {
          return active
        }
      }
    }
    return null
  }

  private cleanupActiveExport(requestId: string): void {
    const active = this.activeExports.get(requestId)
    this.activeExports.delete(requestId)
    if (active?.transferId) {
      this.exportAssembler.abort(active.transferId)
    }
    this.exportAssembler.abort(requestId)
  }

  private async handleMessage(msg: any): Promise<void> {
    if (!msg || typeof msg !== 'object') return

    if (msg.type === 'event') {
      switch (msg.event) {
        case 'dbChanged':
          this.callbacks.onDbChanged?.(String(msg.dbPath || ''), Number(msg.revision || 0))
          return

        case 'exportStart': {
          const header = msg.header as NativeExportHeader | undefined
          const transferId = typeof header?.transferId === 'string' && header.transferId ? header.transferId : null
          if (!header || !transferId) return
          const active = this.findActiveExport(msg.id, transferId)
          if (!active || active.settled || active.finishPromise) return
          if (active.transferId && active.transferId !== transferId) {
            this.exportAssembler.abort(active.transferId)
          }
          active.transferId = transferId
          this.exportAssembler.start(header)
          return
        }

        case 'exportChunk': {
          const transferId = typeof msg.transferId === 'string' && msg.transferId ? msg.transferId : null
          if (!transferId) return
          const active = this.findActiveExport(msg.id, transferId)
          if (!active || active.settled || active.finishPromise) return
          if (active.transferId && active.transferId !== transferId) return
          try {
            this.exportAssembler.pushChunk(transferId, Number(msg.chunkIndex), String(msg.dataBase64 || ''))
          } catch (err) {
            this.exportAssembler.abort(transferId)
            active.settled = {
              ok: false,
              error: err instanceof Error ? err : new Error(String(err))
            }
          }
          return
        }

        case 'exportEnd': {
          const transferId = typeof msg.transferId === 'string' && msg.transferId ? msg.transferId : null
          if (!transferId) return
          const active = this.findActiveExport(msg.id, transferId)
          if (!active || active.settled || active.finishPromise) return
          if (active.transferId && active.transferId !== transferId) return
          active.transferId = transferId
          active.finishPromise = this.exportAssembler.finish(transferId).then(
            (value): SettledExportResult => {
              const result: SettledExportResult = { ok: true, value }
              active.settled = result
              return result
            },
            (err): SettledExportResult => {
              const error = err instanceof Error ? err : new Error(String(err))
              const result: SettledExportResult = { ok: false, error }
              active.settled = result
              return result
            }
          )
          return
        }

        case 'pushStart':
          if (msg.header?.transferId) {
            this.pushAssembler.start(msg.header as NativeExportHeader)
          }
          return

        case 'pushChunk':
          if (typeof msg.transferId === 'string') {
            try {
              this.pushAssembler.pushChunk(msg.transferId, Number(msg.chunkIndex), String(msg.dataBase64 || ''))
            } catch (err) {
              this.pushAssembler.abort(msg.transferId)
              void this.sendPushAck(msg.transferId, false, err instanceof Error ? err.message : String(err))
            }
          }
          return

        case 'pushEnd':
          if (typeof msg.transferId === 'string') {
            const transferId = msg.transferId
            try {
              const assembled = await this.pushAssembler.finish(transferId)
              if (this.callbacks.onPushPayload) {
                const res = await this.callbacks.onPushPayload(assembled.header, assembled.bytes)
                await this.sendPushAck(transferId, res.ok, res.summary)
              } else {
                await this.sendPushAck(transferId, false, '浏览器扩展未注册接收回调')
              }
            } catch (err) {
              await this.sendPushAck(transferId, false, err instanceof Error ? err.message : String(err))
            }
          }
          return

        case 'pushError': {
          const transferId = typeof msg.transferId === 'string' ? msg.transferId : ''
          if (transferId) {
            this.pushAssembler.abort(transferId)
          }
          const error = typeof msg.error === 'string' && msg.error.trim().length > 0 ? msg.error.trim() : '推送传输失败'
          this.callbacks.onPushError?.(transferId, error)
          return
        }

        case 'hostShutdown':
          this.disconnect()
          return
      }
      return
    }

    if (msg.type === 'response' && typeof msg.id === 'string') {
      const pending = this.pendingRpcs.get(msg.id)
      if (!pending) return
      this.pendingRpcs.delete(msg.id)
      clearTimeout(pending.timer)
      if (msg.ok) {
        pending.resolve(msg)
      } else {
        this.cleanupActiveExport(msg.id)
        pending.reject(new Error(String(msg.error || 'Native Host 返回错误')))
      }
    }
  }

  private sendRequest(
    method: string,
    params: Record<string, unknown> = {},
    timeoutMs = 30_000,
    requestId?: string
  ): Promise<any> {
    return new Promise((resolve, reject) => {
      let port: NativePortLike
      try {
        port = this.ensurePort()
      } catch (err) {
        if (requestId) {
          this.cleanupActiveExport(requestId)
        }
        reject(err instanceof Error ? err : new Error(String(err)))
        return
      }
      const id = requestId ?? this.nextRequestId()
      const timer = setTimeout(() => {
        this.pendingRpcs.delete(id)
        this.cleanupActiveExport(id)
        reject(new Error(`Desktop companion request timed out (${method})`))
      }, timeoutMs)

      this.pendingRpcs.set(id, { resolve, reject, timer })
      try {
        port.postMessage({ id, method, ...params })
      } catch (err) {
        clearTimeout(timer)
        this.pendingRpcs.delete(id)
        this.cleanupActiveExport(id)
        this.port = null
        reject(err instanceof Error ? err : new Error(String(err)))
      }
    })
  }

  private async sendPushAck(transferId: string, ok: boolean, summary: string): Promise<void> {
    try {
      await this.sendRequest('pushAck', { transferId, ok, summary }, 5000)
    } catch {
      // Best-effort ack to GUI
    }
  }

  async getStatus(extensionId?: string): Promise<NativeBridgeStatus> {
    try {
      const res = await this.sendRequest('ping', {}, 5000)
      return {
        connected: true,
        version: String(res.version || ''),
        dbPath: String(res.dbPath || ''),
        dbExists: Boolean(res.dbExists),
        extensionId
      }
    } catch (err) {
      const rawMsg = err instanceof Error ? err.message : this.lastError || String(err)
      const classified =
        this.lastErrorCode && this.lastDiagnosticDetail
          ? { errorCode: this.lastErrorCode, diagnosticDetail: this.lastDiagnosticDetail }
          : classifyNativeBridgeError(rawMsg)
      return {
        connected: false,
        extensionId,
        error: rawMsg,
        errorCode: classified.errorCode,
        diagnosticDetail: classified.diagnosticDetail
      }
    }
  }

  async listOrSearchItemsPage(options: NativeListPageOptions = {}): Promise<NativeListPageResult> {
    const kind = options.kind || 'all'
    const trimmed = (options.query || '').trim()
    const method = trimmed ? 'searchItems' : 'listItems'
    const offset =
      typeof options.offset === 'number' && Number.isFinite(options.offset) && options.offset >= 0
        ? Math.floor(options.offset)
        : 0
    const limit =
      typeof options.limit === 'number' && Number.isFinite(options.limit) && options.limit >= 1
        ? Math.floor(options.limit)
        : NATIVE_SIDEPANEL_PAGE_LIMIT
    const includeStats = options.includeStats ?? offset === 0

    const params: Record<string, unknown> = trimmed
      ? { kind, query: trimmed, offset, limit, includeStats }
      : { kind, offset, limit, includeStats }

    const res = await this.sendRequest(method, params, 15_000)
    const items = Array.isArray(res.items) ? (res.items as NativeDbItemSummary[]) : []
    const dbPath = res.dbPath ? String(res.dbPath) : ''
    const stats = res.stats ? (res.stats as NativeDbStats) : undefined
    const nextOffset =
      typeof res.nextOffset === 'number' && Number.isFinite(res.nextOffset) ? res.nextOffset : offset + items.length
    const hasMore = res.hasMore === true && nextOffset > offset && items.length > 0
    const totalMatched =
      typeof res.totalMatched === 'number' && Number.isFinite(res.totalMatched)
        ? res.totalMatched
        : hasMore
          ? nextOffset
          : offset + items.length

    return {
      dbPath,
      items,
      stats,
      totalMatched,
      hasMore,
      nextOffset
    }
  }

  async listOrSearchItems(
    kind = 'all',
    query = ''
  ): Promise<{ dbPath: string; items: NativeDbItemSummary[]; stats: NativeDbStats }> {
    const trimmed = query.trim()
    const method = trimmed ? 'searchItems' : 'listItems'
    const baseParams = trimmed ? { kind, query: trimmed } : { kind }

    const items: NativeDbItemSummary[] = []
    const seenIds = new Set<string>()
    let offset = 0
    let dbPath = ''
    let stats: NativeDbStats = {
      total_items: 0,
      pinned_items: 0,
      total_raw_bytes: 0,
      total_stored_bytes: 0
    }

    for (let page = 0; page < NATIVE_MAX_LIST_PAGES; page++) {
      const res = await this.sendRequest(method, { ...baseParams, offset, limit: NATIVE_LIST_PAGE_LIMIT }, 15_000)
      if (res.dbPath) {
        dbPath = String(res.dbPath)
      }
      if (res.stats) {
        stats = res.stats as NativeDbStats
      }
      const pageItems = Array.isArray(res.items) ? (res.items as NativeDbItemSummary[]) : []
      for (const item of pageItems) {
        if (item && typeof item.id === 'string') {
          if (seenIds.has(item.id)) continue
          seenIds.add(item.id)
        }
        items.push(item)
      }

      if (res.hasMore !== true) {
        break
      }

      const nextOffset =
        typeof res.nextOffset === 'number' && Number.isFinite(res.nextOffset)
          ? res.nextOffset
          : offset + pageItems.length
      if (nextOffset <= offset || pageItems.length === 0) {
        break
      }
      offset = nextOffset
    }

    return { dbPath, items, stats }
  }

  async exportItems(
    itemIds: string[],
    restoreMode?: RestoreMode,
    options: { redactSecrets?: boolean; allowExcludedPlainText?: boolean } = {}
  ): Promise<{ header: NativeExportHeader; bytes: Uint8Array }> {
    const requestId = this.nextRequestId()
    const active: ActiveExportTransfer = {
      transferId: null,
      finishPromise: null,
      settled: null
    }
    this.activeExports.set(requestId, active)
    try {
      const payload: Record<string, unknown> = { itemIds, restoreMode }
      if (options.redactSecrets) payload.redactSecrets = true
      if (options.allowExcludedPlainText) payload.allowExcludedPlainText = true
      const res = await this.sendRequest('exportItems', payload, 60_000, requestId)
      if (active.settled) {
        if (!active.settled.ok) {
          throw active.settled.error
        }
        return active.settled.value
      }
      if (active.finishPromise) {
        const result = await active.finishPromise
        if (!result.ok) {
          throw result.error
        }
        return result.value
      }
      const transferId = typeof res.transferId === 'string' ? res.transferId : ''
      if (transferId) {
        this.exportAssembler.abort(transferId)
      }
      throw new Error('未收到完整的分片数据流')
    } finally {
      this.cleanupActiveExport(requestId)
    }
  }

  disconnect(): void {
    const port = this.port
    this.port = null
    this.exportAssembler.clear()
    this.pushAssembler.clear()
    this.activeExports.clear()
    for (const [, pending] of this.pendingRpcs) {
      clearTimeout(pending.timer)
      pending.reject(new Error('Desktop companion host disconnected.'))
    }
    this.pendingRpcs.clear()
    try {
      port?.disconnect?.()
    } catch {}
  }
}
