import { base64ToBytes, sha256Hex } from '../../../protocol/ts/archiveEnvelope'
import { extApi } from '../shared/browserApi'
import type { NativeBridgeStatus, NativeDbItemSummary, NativeDbStats } from '../shared/messages'
import type { RestoreMode } from '../shared/settings'

export const NATIVE_HOST_NAME = 'io.cliprelay.reader'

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
  onMessage: { addListener: (cb: (msg: unknown) => void) => void }
  onDisconnect: { addListener: (cb: () => void) => void }
}

interface PendingChunkTransfer {
  header: NativeExportHeader
  chunks: (Uint8Array | undefined)[]
  receivedCount: number
}

interface PendingRpc {
  resolve: (value: Record<string, unknown>) => void
  reject: (err: Error) => void
  timer: ReturnType<typeof setTimeout>
}

export interface NativeBridgeCallbacks {
  onDbChanged?: (dbPath: string, revision: number) => void
  onPushPayload?: (header: NativeExportHeader, bytes: Uint8Array) => Promise<{ ok: boolean; summary: string }>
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
  private reqSeq = 0
  private readonly pendingRpcs = new Map<string, PendingRpc>()
  private readonly exportAssembler = new NativeChunkAssembler()
  private readonly pushAssembler = new NativeChunkAssembler()
  private readonly completedExports = new Map<string, Promise<{ header: NativeExportHeader; bytes: Uint8Array }>>()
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
        if (!extApi?.runtime?.connectNative) {
          throw new Error('当前浏览器环境不支持 Native Messaging')
        }
        return extApi.runtime.connectNative(hostName)
      })
    this.getLastRuntimeError = deps?.getLastRuntimeError ?? (() => extApi?.runtime?.lastError?.message)
  }

  private ensurePort(): NativePortLike {
    if (this.port) return this.port
    const port = this.connectFn(NATIVE_HOST_NAME)
    this.port = port
    this.lastError = null

    port.onMessage.addListener((msg: unknown) => {
      void this.handleMessage(msg)
    })

    port.onDisconnect.addListener(() => {
      const runtimeErr = this.getLastRuntimeError()
      this.lastError =
        runtimeErr ||
        '未检测到已注册的 clip-relay-reader.exe Native Messaging 宿主（请在读库软件「浏览器桥接」一键注册）'
      this.port = null
      this.exportAssembler.clear()
      this.pushAssembler.clear()
      this.completedExports.clear()
      for (const [, pending] of this.pendingRpcs) {
        clearTimeout(pending.timer)
        pending.reject(new Error(this.lastError))
      }
      this.pendingRpcs.clear()
    })

    return port
  }

  private async handleMessage(rawMsg: unknown): Promise<void> {
    if (!rawMsg || typeof rawMsg !== 'object') return
    const msg = rawMsg as Record<string, unknown>

    if (msg.type === 'event') {
      const header =
        msg.header && typeof msg.header === 'object' ? (msg.header as Partial<NativeExportHeader>) : undefined
      switch (msg.event) {
        case 'dbChanged':
          this.callbacks.onDbChanged?.(String(msg.dbPath || ''), Number(msg.revision || 0))
          return

        case 'exportStart':
          if (header?.transferId) {
            this.exportAssembler.start(header as NativeExportHeader)
          }
          return

        case 'exportChunk':
          if (typeof msg.transferId === 'string') {
            try {
              this.exportAssembler.pushChunk(msg.transferId, Number(msg.chunkIndex), String(msg.dataBase64 || ''))
            } catch (err) {
              this.completedExports.set(
                msg.transferId,
                Promise.reject(err instanceof Error ? err : new Error(String(err)))
              )
            }
          }
          return

        case 'exportEnd':
          if (typeof msg.transferId === 'string' && !this.completedExports.has(msg.transferId)) {
            this.completedExports.set(msg.transferId, this.exportAssembler.finish(msg.transferId))
          }
          return

        case 'pushStart':
          if (header?.transferId) {
            this.pushAssembler.start(header as NativeExportHeader)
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

        case 'pushError':
          if (typeof msg.transferId === 'string') {
            this.pushAssembler.abort(msg.transferId)
          }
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
        pending.reject(new Error(String(msg.error || 'Native Host 返回错误')))
      }
    }
  }

  private sendRequest(
    method: string,
    params: Record<string, unknown> = {},
    timeoutMs = 30_000
  ): Promise<Record<string, unknown>> {
    return new Promise((resolve, reject) => {
      let port: NativePortLike
      try {
        port = this.ensurePort()
      } catch (err) {
        reject(err instanceof Error ? err : new Error(String(err)))
        return
      }
      const id = `nr_${Date.now()}_${++this.reqSeq}`
      const timer = setTimeout(() => {
        this.pendingRpcs.delete(id)
        reject(new Error(`Native Messaging 请求超时 (${method})`))
      }, timeoutMs)

      this.pendingRpcs.set(id, { resolve, reject, timer })
      try {
        port.postMessage({ id, method, ...params })
      } catch (err) {
        clearTimeout(timer)
        this.pendingRpcs.delete(id)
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
      return {
        connected: false,
        extensionId,
        error: err instanceof Error ? err.message : this.lastError || String(err)
      }
    }
  }

  async listOrSearchItems(
    kind = 'all',
    query = ''
  ): Promise<{ dbPath: string; items: NativeDbItemSummary[]; stats: NativeDbStats }> {
    const trimmed = query.trim()
    const res = trimmed
      ? await this.sendRequest('searchItems', { kind, query: trimmed }, 15_000)
      : await this.sendRequest('listItems', { kind }, 15_000)
    return {
      dbPath: String(res.dbPath || ''),
      items: Array.isArray(res.items) ? (res.items as NativeDbItemSummary[]) : [],
      stats: (res.stats || {
        total_items: 0,
        pinned_items: 0,
        total_raw_bytes: 0,
        total_stored_bytes: 0
      }) as NativeDbStats
    }
  }

  async exportItems(
    itemIds: string[],
    restoreMode?: RestoreMode
  ): Promise<{ header: NativeExportHeader; bytes: Uint8Array }> {
    const res = await this.sendRequest('exportItems', { itemIds, restoreMode }, 60_000)
    const transferId = String(res.transferId || '')
    const pending = this.completedExports.get(transferId)
    this.completedExports.delete(transferId)
    if (!pending) {
      throw new Error('未收到完整的分片数据流')
    }
    return await pending
  }

  disconnect(): void {
    try {
      this.port?.disconnect?.()
    } catch {}
    this.port = null
  }
}
