import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  NATIVE_HOST_NAME,
  NATIVE_LIST_PAGE_LIMIT,
  NATIVE_MAX_LIST_PAGES,
  NATIVE_SIDEPANEL_PAGE_LIMIT,
  NativeChunkAssembler,
  type NativeExportHeader,
  type NativePortLike,
  NativeReaderBridge
} from '../browser-extension/src/background/nativeBridge'
import { classifyNativeBridgeError, describeNativeBridgeError } from '../browser-extension/src/shared/bridgeCopy'
import { bytesToBase64, sha256Hex } from '../protocol/ts/archiveEnvelope'

function createMockPort() {
  const messageListeners: Array<(msg: any) => void> = []
  const disconnectListeners: Array<() => void> = []
  const posted: any[] = []
  const port: NativePortLike = {
    postMessage: (msg: any) => {
      posted.push(msg)
    },
    disconnect: () => {
      for (const fn of disconnectListeners) fn()
    },
    onMessage: {
      addListener: (cb) => messageListeners.push(cb)
    },
    onDisconnect: {
      addListener: (cb) => disconnectListeners.push(cb)
    }
  }
  return {
    port,
    posted,
    emitMessage: (msg: any) => {
      for (const fn of messageListeners) fn(msg)
    },
    emitDisconnect: () => {
      for (const fn of disconnectListeners) fn()
    }
  }
}

describe('Native Messaging reader bridge', () => {
  it('reassembles 512 KiB chunks and verifies SHA-256 integrity', async () => {
    const raw = new Uint8Array(1_200_000)
    for (let i = 0; i < raw.length; i++) raw[i] = (i * 41 + 7) & 0xff
    const sha = await sha256Hex(raw)
    const chunkSize = 512 * 1024
    const totalChunks = Math.ceil(raw.length / chunkSize)
    assert.equal(totalChunks, 3)

    const assembler = new NativeChunkAssembler()
    const header: NativeExportHeader = {
      transferId: 'tx-1',
      archiveName: 'demo.zip',
      isPlainText: false,
      totalBytes: raw.length,
      totalChunks,
      sha256: sha,
      fileCount: 10,
      mediaCount: 2
    }
    assembler.start(header)
    for (let i = 0; i < totalChunks; i++) {
      const slice = raw.subarray(i * chunkSize, Math.min(raw.length, (i + 1) * chunkSize))
      assembler.pushChunk('tx-1', i, bytesToBase64(slice))
    }
    const result = await assembler.finish('tx-1')
    assert.equal(result.header.archiveName, 'demo.zip')
    assert.deepEqual(result.bytes, raw)
  })

  it('rejects corrupted chunks when SHA-256 mismatches', async () => {
    const raw = new TextEncoder().encode('ClipRelay lossless payload')
    const assembler = new NativeChunkAssembler()
    assembler.start({
      transferId: 'tx-bad',
      archiveName: 'corrupt.txt',
      isPlainText: true,
      totalBytes: raw.length,
      totalChunks: 1,
      sha256: '0'.repeat(64),
      fileCount: 1,
      mediaCount: 0
    })
    assembler.pushChunk('tx-bad', 0, bytesToBase64(raw))
    await assert.rejects(() => assembler.finish('tx-bad'), /SHA-256/)
  })

  it('handles graceful disconnect, RPC export streaming, and GUI pushToBrowser -> pushAck loop', async () => {
    const mock = createMockPort()
    let capturedHostName = ''
    let dbChangedEvents = 0
    let receivedPushText = ''

    const bridge = new NativeReaderBridge(
      {
        onDbChanged: () => {
          dbChangedEvents += 1
        },
        onPushPayload: async (_header, bytes) => {
          receivedPushText = new TextDecoder().decode(bytes)
          return { ok: true, summary: '注入成功 (1 个附件)' }
        }
      },
      {
        connectNative: (name) => {
          capturedHostName = name
          return mock.port
        },
        getLastRuntimeError: () => 'Specified native messaging host not found.'
      }
    )

    // 1. Ping RPC
    const statusPromise = bridge.getStatus('aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa')
    assert.equal(capturedHostName, NATIVE_HOST_NAME)
    assert.equal(mock.posted.length, 1)
    assert.equal(mock.posted[0].method, 'ping')
    mock.emitMessage({
      id: mock.posted[0].id,
      type: 'response',
      ok: true,
      version: '1.2.2',
      dbPath: 'C:\\Users\\demo\\AppData\\Roaming\\clip-relay\\relay.db',
      dbExists: true
    })
    const status = await statusPromise
    assert.equal(status.connected, true)
    assert.equal(status.dbExists, true)

    // 2. dbChanged notification
    mock.emitMessage({ type: 'event', event: 'dbChanged', dbPath: 'relay.db', revision: 5 })
    assert.equal(dbChangedEvents, 1)

    // 3. GUI-initiated pushToBrowser flow -> reassembles and posts pushAck back to host
    const pushBytes = new TextEncoder().encode('Hello from clip-relay-reader.exe')
    const pushSha = await sha256Hex(pushBytes)
    mock.emitMessage({
      type: 'event',
      event: 'pushStart',
      header: {
        transferId: 'gui-99',
        archiveName: 'note.txt',
        isPlainText: true,
        totalBytes: pushBytes.length,
        totalChunks: 1,
        sha256: pushSha,
        fileCount: 1,
        mediaCount: 0
      }
    })
    mock.emitMessage({
      type: 'event',
      event: 'pushChunk',
      transferId: 'gui-99',
      chunkIndex: 0,
      totalChunks: 1,
      dataBase64: bytesToBase64(pushBytes)
    })
    mock.emitMessage({ type: 'event', event: 'pushEnd', transferId: 'gui-99', ok: true })
    await new Promise((r) => setTimeout(r, 20))
    assert.equal(receivedPushText, 'Hello from clip-relay-reader.exe')
    const ackMsg = mock.posted.find((m) => m.method === 'pushAck')
    assert.ok(ackMsg, 'expected pushAck posted back to native host')
    assert.equal(ackMsg.transferId, 'gui-99')
    assert.equal(ackMsg.ok, true)

    // 4. Graceful degradation when host disconnects (unregistered host)
    const failingList = bridge.listOrSearchItems('all', '')
    mock.emitDisconnect()
    await assert.rejects(() => failingList, /native messaging host/i)
  })

  it('classifies raw browser errors into structured errorCode and plain-language user copy', () => {
    const missing = classifyNativeBridgeError('Specified native messaging host not found.')
    assert.equal(missing.errorCode, 'host_not_found')
    assert.equal(missing.diagnosticDetail, 'Specified native messaging host not found.')

    const unsupported = classifyNativeBridgeError('Browser runtime does not support connectNative.')
    assert.equal(unsupported.errorCode, 'browser_unsupported')

    const timeout = classifyNativeBridgeError('Desktop companion request timed out (ping)')
    assert.equal(timeout.errorCode, 'timeout')

    const disconnected = classifyNativeBridgeError('Native host has exited.')
    assert.equal(disconnected.errorCode, 'disconnected')

    for (const code of ['host_not_found', 'browser_unsupported', 'timeout', 'disconnected', 'unknown'] as const) {
      const copy = describeNativeBridgeError({ connected: false, errorCode: code })
      const combined = `${copy.pillText} ${copy.emptyTitle} ${copy.emptyHint}`
      assert.doesNotMatch(combined, /HKCU|Native Messaging|clip-relay-reader\.exe|relay\.db/i)
    }
  })

  it('returns structured errorCode and diagnosticDetail from getStatus when disconnected', async () => {
    const mock = createMockPort()
    const bridge = new NativeReaderBridge(
      {},
      {
        connectNative: () => mock.port,
        getLastRuntimeError: () => 'Specified native messaging host not found.'
      }
    )

    const statusPromise = bridge.getStatus('bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb')
    mock.emitDisconnect()
    const status = await statusPromise
    assert.equal(status.connected, false)
    assert.equal(status.errorCode, 'host_not_found')
    assert.equal(status.diagnosticDetail, 'Specified native messaging host not found.')
    assert.equal(status.extensionId, 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb')
  })

  async function withUnhandledRejectionGuard(run: () => Promise<void>): Promise<void> {
    const unhandled: unknown[] = []
    const onUnhandled = (reason: unknown) => {
      unhandled.push(reason)
    }
    process.on('unhandledRejection', onUnhandled)
    try {
      await run()
      await new Promise((resolve) => setImmediate(resolve))
    } finally {
      process.off('unhandledRejection', onUnhandled)
    }
    assert.deepEqual(unhandled, [], `expected zero unhandled rejections, got: ${String(unhandled[0])}`)
  }

  function getBridgeExportCounts(bridge: NativeReaderBridge): { transfers: number; activeExports: number } {
    const internal = bridge as unknown as {
      exportAssembler: { transfers: Map<string, unknown> }
      activeExports: Map<string, unknown>
    }
    return {
      transfers: internal.exportAssembler.transfers.size,
      activeExports: internal.activeExports.size
    }
  }

  it('aborts export chunks on out-of-bounds exportChunk error without unhandled rejections or leaks', async () => {
    await withUnhandledRejectionGuard(async () => {
      const mock = createMockPort()
      const bridge = new NativeReaderBridge({}, { connectNative: () => mock.port })

      const payload = new TextEncoder().encode('partial-chunk-data')
      const sha = await sha256Hex(payload)
      const exportPromise = bridge.exportItems(['item-1'])
      const reqId = mock.posted[0].id as string

      mock.emitMessage({
        id: reqId,
        type: 'event',
        event: 'exportStart',
        header: {
          transferId: reqId,
          archiveName: 'broken.zip',
          isPlainText: false,
          totalBytes: payload.length,
          totalChunks: 2,
          sha256: sha,
          fileCount: 1,
          mediaCount: 0
        }
      })
      mock.emitMessage({
        id: reqId,
        type: 'event',
        event: 'exportChunk',
        transferId: reqId,
        chunkIndex: 0,
        totalChunks: 2,
        dataBase64: bytesToBase64(payload)
      })
      assert.equal(getBridgeExportCounts(bridge).transfers, 1)

      // Out-of-bounds chunk should immediately abort buffered chunks and record settled error
      mock.emitMessage({
        id: reqId,
        type: 'event',
        event: 'exportChunk',
        transferId: reqId,
        chunkIndex: 99,
        totalChunks: 2,
        dataBase64: bytesToBase64(payload)
      })
      assert.equal(getBridgeExportCounts(bridge).transfers, 0)

      // Subsequent chunks and exportEnd for the failed transfer must be ignored
      mock.emitMessage({
        id: reqId,
        type: 'event',
        event: 'exportChunk',
        transferId: reqId,
        chunkIndex: 1,
        totalChunks: 2,
        dataBase64: bytesToBase64(payload)
      })
      mock.emitMessage({
        id: reqId,
        type: 'event',
        event: 'exportEnd',
        transferId: reqId,
        ok: true
      })

      mock.emitMessage({
        id: reqId,
        type: 'response',
        ok: true,
        transferId: reqId
      })

      await assert.rejects(() => exportPromise, /分片索引越界: 99\/2/)
      assert.deepEqual(getBridgeExportCounts(bridge), { transfers: 0, activeExports: 0 })
    })
  })

  it('rejects exportEnd SHA-256 and byte-length mismatches without unhandled rejections', async () => {
    await withUnhandledRejectionGuard(async () => {
      const mock = createMockPort()
      const bridge = new NativeReaderBridge({}, { connectNative: () => mock.port })

      // Case 1: SHA-256 mismatch with delayed ok: true RPC response
      const payload = new TextEncoder().encode('corrupted-export-payload')
      const exportPromise1 = bridge.exportItems(['item-sha'])
      const reqId1 = mock.posted[0].id as string

      mock.emitMessage({
        id: reqId1,
        type: 'event',
        event: 'exportStart',
        header: {
          transferId: reqId1,
          archiveName: 'bad-sha.txt',
          isPlainText: true,
          totalBytes: payload.length,
          totalChunks: 1,
          sha256: '0'.repeat(64),
          fileCount: 1,
          mediaCount: 0
        }
      })
      mock.emitMessage({
        id: reqId1,
        type: 'event',
        event: 'exportChunk',
        transferId: reqId1,
        chunkIndex: 0,
        totalChunks: 1,
        dataBase64: bytesToBase64(payload)
      })
      mock.emitMessage({
        id: reqId1,
        type: 'event',
        event: 'exportEnd',
        transferId: reqId1,
        ok: true
      })

      // Allow async SHA-256 verification to reject before RPC response arrives
      await new Promise((resolve) => setTimeout(resolve, 20))
      mock.emitMessage({
        id: reqId1,
        type: 'response',
        ok: true,
        transferId: reqId1
      })

      await assert.rejects(() => exportPromise1, /SHA-256/)
      assert.deepEqual(getBridgeExportCounts(bridge), { transfers: 0, activeExports: 0 })

      // Case 2: byte-length mismatch followed by ok: false RPC response
      const exportPromise2 = bridge.exportItems(['item-len'])
      const reqId2 = mock.posted[1].id as string

      mock.emitMessage({
        id: reqId2,
        type: 'event',
        event: 'exportStart',
        header: {
          transferId: reqId2,
          archiveName: 'bad-len.txt',
          isPlainText: true,
          totalBytes: payload.length + 100,
          totalChunks: 1,
          sha256: await sha256Hex(payload),
          fileCount: 1,
          mediaCount: 0
        }
      })
      mock.emitMessage({
        id: reqId2,
        type: 'event',
        event: 'exportChunk',
        transferId: reqId2,
        chunkIndex: 0,
        totalChunks: 1,
        dataBase64: bytesToBase64(payload)
      })
      mock.emitMessage({
        id: reqId2,
        type: 'event',
        event: 'exportEnd',
        transferId: reqId2,
        ok: true
      })
      await new Promise((resolve) => setTimeout(resolve, 20))
      mock.emitMessage({
        id: reqId2,
        type: 'response',
        ok: false,
        error: '导出写入中断'
      })

      await assert.rejects(() => exportPromise2, /导出写入中断/)
      assert.deepEqual(getBridgeExportCounts(bridge), { transfers: 0, activeExports: 0 })
    })
  })

  it('discards late export frames after exportItems timeout without retaining buffers', async (t) => {
    await withUnhandledRejectionGuard(async () => {
      const mock = createMockPort()
      const bridge = new NativeReaderBridge({}, { connectNative: () => mock.port })
      const payload = new Uint8Array(64 * 1024).fill(0xab)
      const sha = await sha256Hex(payload)

      t.mock.timers.enable({ apis: ['setTimeout'] })
      try {
        const exportPromise = bridge.exportItems(['item-slow'])
        const reqId = mock.posted[0].id as string

        // Trigger the 60s RPC timeout
        t.mock.timers.tick(60_000)

        // Emit late exportStart, exportChunk, and exportEnd frames immediately after timeout
        mock.emitMessage({
          id: reqId,
          type: 'event',
          event: 'exportStart',
          header: {
            transferId: reqId,
            archiveName: 'late.zip',
            isPlainText: false,
            totalBytes: payload.length,
            totalChunks: 1,
            sha256: sha,
            fileCount: 1,
            mediaCount: 0
          }
        })
        mock.emitMessage({
          id: reqId,
          type: 'event',
          event: 'exportChunk',
          transferId: reqId,
          chunkIndex: 0,
          totalChunks: 1,
          dataBase64: bytesToBase64(payload)
        })
        mock.emitMessage({
          id: reqId,
          type: 'event',
          event: 'exportEnd',
          transferId: reqId,
          ok: true
        })

        await assert.rejects(() => exportPromise, /timed out \(exportItems\)/)
        assert.deepEqual(getBridgeExportCounts(bridge), { transfers: 0, activeExports: 0 })
      } finally {
        t.mock.timers.reset()
      }
    })
  })

  it('aborts partial export chunks on ok: false RPC response and supports concurrent exportItems', async () => {
    await withUnhandledRejectionGuard(async () => {
      const mock = createMockPort()
      const bridge = new NativeReaderBridge({}, { connectNative: () => mock.port })

      const okPayload = new TextEncoder().encode('concurrent-success-payload')
      const okSha = await sha256Hex(okPayload)
      const partialPayload = new TextEncoder().encode('partial-chunk-before-error')

      const exportFail = bridge.exportItems(['item-fail'])
      const exportOk = bridge.exportItems(['item-ok'])
      const failReqId = mock.posted[0].id as string
      const okReqId = mock.posted[1].id as string

      mock.emitMessage({
        id: failReqId,
        type: 'event',
        event: 'exportStart',
        header: {
          transferId: failReqId,
          archiveName: 'fail.zip',
          isPlainText: false,
          totalBytes: partialPayload.length * 2,
          totalChunks: 2,
          sha256: '1'.repeat(64),
          fileCount: 1,
          mediaCount: 0
        }
      })
      mock.emitMessage({
        id: failReqId,
        type: 'event',
        event: 'exportChunk',
        transferId: failReqId,
        chunkIndex: 0,
        totalChunks: 2,
        dataBase64: bytesToBase64(partialPayload)
      })
      mock.emitMessage({
        id: okReqId,
        type: 'event',
        event: 'exportStart',
        header: {
          transferId: okReqId,
          archiveName: 'ok.txt',
          isPlainText: true,
          totalBytes: okPayload.length,
          totalChunks: 1,
          sha256: okSha,
          fileCount: 1,
          mediaCount: 0
        }
      })
      assert.deepEqual(getBridgeExportCounts(bridge), { transfers: 2, activeExports: 2 })

      // Fail first export via ok: false RPC response -> only first transfer is aborted
      mock.emitMessage({
        id: failReqId,
        type: 'response',
        ok: false,
        error: '发送分片失败: broken pipe'
      })
      await assert.rejects(() => exportFail, /发送分片失败/)
      assert.deepEqual(getBridgeExportCounts(bridge), { transfers: 1, activeExports: 1 })

      // Complete second concurrent export cleanly
      mock.emitMessage({
        id: okReqId,
        type: 'event',
        event: 'exportChunk',
        transferId: okReqId,
        chunkIndex: 0,
        totalChunks: 1,
        dataBase64: bytesToBase64(okPayload)
      })
      mock.emitMessage({
        id: okReqId,
        type: 'event',
        event: 'exportEnd',
        transferId: okReqId,
        ok: true
      })
      mock.emitMessage({
        id: okReqId,
        type: 'response',
        ok: true,
        transferId: okReqId
      })

      const result = await exportOk
      assert.equal(result.header.archiveName, 'ok.txt')
      assert.deepEqual(result.bytes, okPayload)
      assert.deepEqual(getBridgeExportCounts(bridge), { transfers: 0, activeExports: 0 })
    })
  })

  it('clears active exports and chunk buffers on postMessage error and native port disconnect', async () => {
    await withUnhandledRejectionGuard(async () => {
      // Case 1: postMessage throws
      const throwingPort: NativePortLike = {
        postMessage: () => {
          throw new Error('Attempting to use a disconnected port object')
        },
        onMessage: { addListener: () => {} },
        onDisconnect: { addListener: () => {} }
      }
      const bridge1 = new NativeReaderBridge({}, { connectNative: () => throwingPort })
      await assert.rejects(() => bridge1.exportItems(['item-throw']), /disconnected port/)
      assert.deepEqual(getBridgeExportCounts(bridge1), { transfers: 0, activeExports: 0 })

      // Case 2: native port disconnects mid-transfer
      const mock = createMockPort()
      const bridge2 = new NativeReaderBridge(
        {},
        {
          connectNative: () => mock.port,
          getLastRuntimeError: () => 'Native host has exited.'
        }
      )
      const exportPromise = bridge2.exportItems(['item-dc'])
      const reqId = mock.posted[0].id as string
      mock.emitMessage({
        id: reqId,
        type: 'event',
        event: 'exportStart',
        header: {
          transferId: reqId,
          archiveName: 'dc.zip',
          isPlainText: false,
          totalBytes: 10,
          totalChunks: 2,
          sha256: '2'.repeat(64),
          fileCount: 1,
          mediaCount: 0
        }
      })
      assert.deepEqual(getBridgeExportCounts(bridge2), { transfers: 1, activeExports: 1 })
      mock.emitDisconnect()
      await assert.rejects(() => exportPromise, /Native host has exited/)
      assert.deepEqual(getBridgeExportCounts(bridge2), { transfers: 0, activeExports: 0 })
    })
  })

  function makeSummary(id: string, title = `Item ${id}`) {
    return {
      id,
      kind: 'text' as const,
      title,
      mime: 'text/plain',
      raw_size: 128,
      file_count: 1,
      media_count: 0,
      estimated_tokens: 32,
      pinned: false,
      created_at: 1000,
      updated_at: 2000,
      preview_text: `preview-${id}`,
      blob_sha256: 'a'.repeat(64)
    }
  }

  it('paginates listItems and searchItems sequentially and deduplicates overlapping IDs across pages', async () => {
    const mock = createMockPort()
    const stats = {
      total_items: 2500,
      pinned_items: 3,
      total_raw_bytes: 1_000_000,
      total_stored_bytes: 500_000
    }

    // Intercept postMessage to reply asynchronously with paginated responses
    const origPost = mock.port.postMessage
    mock.port.postMessage = (msg: any) => {
      origPost(msg)
      queueMicrotask(() => {
        if (msg.method === 'listItems') {
          if (msg.offset === 0) {
            mock.emitMessage({
              id: msg.id,
              type: 'response',
              ok: true,
              dbPath: 'C:\\relay.db',
              items: [makeSummary('a'), makeSummary('b'), makeSummary('c')],
              stats,
              totalMatched: 5,
              hasMore: true,
              nextOffset: 3
            })
          } else if (msg.offset === 3) {
            // Simulate concurrent write shifting 'c' into page 2
            mock.emitMessage({
              id: msg.id,
              type: 'response',
              ok: true,
              dbPath: 'C:\\relay.db',
              items: [makeSummary('c'), makeSummary('d'), makeSummary('e')],
              stats,
              totalMatched: 6,
              hasMore: false,
              nextOffset: 6
            })
          }
        } else if (msg.method === 'searchItems') {
          if (msg.offset === 0) {
            mock.emitMessage({
              id: msg.id,
              type: 'response',
              ok: true,
              dbPath: 'C:\\relay.db',
              items: [makeSummary('s1'), makeSummary('s2')],
              stats,
              totalMatched: 3,
              hasMore: true,
              nextOffset: 2
            })
          } else if (msg.offset === 2) {
            mock.emitMessage({
              id: msg.id,
              type: 'response',
              ok: true,
              dbPath: 'C:\\relay.db',
              items: [makeSummary('s3')],
              stats,
              totalMatched: 3,
              hasMore: false,
              nextOffset: 3
            })
          }
        }
      })
    }

    const bridge = new NativeReaderBridge({}, { connectNative: () => mock.port })

    const listed = await bridge.listOrSearchItems('all', '')
    assert.equal(listed.dbPath, 'C:\\relay.db')
    assert.deepEqual(listed.stats, stats)
    assert.deepEqual(
      listed.items.map((it) => it.id),
      ['a', 'b', 'c', 'd', 'e']
    )
    assert.equal(mock.posted.length, 2)
    assert.equal(mock.posted[0].method, 'listItems')
    assert.equal(mock.posted[0].offset, 0)
    assert.equal(mock.posted[0].limit, NATIVE_LIST_PAGE_LIMIT)
    assert.equal(mock.posted[1].offset, 3)
    assert.equal(mock.posted[1].limit, NATIVE_LIST_PAGE_LIMIT)

    const searched = await bridge.listOrSearchItems('text', '  needle  ')
    assert.deepEqual(
      searched.items.map((it) => it.id),
      ['s1', 's2', 's3']
    )
    assert.equal(mock.posted.length, 4)
    assert.equal(mock.posted[2].method, 'searchItems')
    assert.equal(mock.posted[2].query, 'needle')
    assert.equal(mock.posted[2].offset, 0)
    assert.equal(mock.posted[3].offset, 2)
  })

  it('treats omitted hasMore as a single complete page for legacy hosts and guards non-advancing cursors', async () => {
    const mock = createMockPort()
    const origPost = mock.port.postMessage
    let callCount = 0
    mock.port.postMessage = (msg: any) => {
      origPost(msg)
      callCount += 1
      const currentCall = callCount
      queueMicrotask(() => {
        if (currentCall === 1) {
          // Legacy host: omits hasMore and nextOffset
          mock.emitMessage({
            id: msg.id,
            type: 'response',
            ok: true,
            dbPath: 'C:\\legacy.db',
            items: [makeSummary('legacy-1'), makeSummary('legacy-2')],
            stats: { total_items: 2, pinned_items: 0, total_raw_bytes: 256, total_stored_bytes: 256 }
          })
        } else {
          // Malformed host: hasMore: true with non-advancing nextOffset
          mock.emitMessage({
            id: msg.id,
            type: 'response',
            ok: true,
            dbPath: 'C:\\broken.db',
            items: [makeSummary('stuck-1')],
            hasMore: true,
            nextOffset: 0
          })
        }
      })
    }

    const bridge = new NativeReaderBridge({}, { connectNative: () => mock.port })

    const legacy = await bridge.listOrSearchItems('all', '')
    assert.equal(legacy.dbPath, 'C:\\legacy.db')
    assert.deepEqual(
      legacy.items.map((it) => it.id),
      ['legacy-1', 'legacy-2']
    )
    assert.equal(mock.posted.length, 1)

    const stalled = await bridge.listOrSearchItems('all', '')
    assert.deepEqual(
      stalled.items.map((it) => it.id),
      ['stuck-1']
    )
    assert.equal(mock.posted.length, 2)
  })

  it('caps runaway pagination at NATIVE_MAX_LIST_PAGES when host always returns hasMore: true', async () => {
    const mock = createMockPort()
    const origPost = mock.port.postMessage
    mock.port.postMessage = (msg: any) => {
      origPost(msg)
      queueMicrotask(() => {
        const offset = typeof msg.offset === 'number' ? msg.offset : 0
        mock.emitMessage({
          id: msg.id,
          type: 'response',
          ok: true,
          dbPath: 'C:\\runaway.db',
          items: [makeSummary(`runaway-${offset}`)],
          stats: { total_items: 999999, pinned_items: 0, total_raw_bytes: 1024, total_stored_bytes: 1024 },
          hasMore: true,
          nextOffset: offset + 1
        })
      })
    }

    const bridge = new NativeReaderBridge({}, { connectNative: () => mock.port })
    const result = await bridge.listOrSearchItems('all', '')

    assert.equal(NATIVE_MAX_LIST_PAGES, 200)
    assert.equal(mock.posted.length, NATIVE_MAX_LIST_PAGES)
    assert.equal(result.items.length, 200)
  })

  it('clears stale errorCode before synchronous connectNative throw in ensurePort', async () => {
    let runtimeErr: string | undefined = 'Specified native messaging host not found.'
    let attempt = 0
    const mock = createMockPort()

    const bridge = new NativeReaderBridge(
      {},
      {
        connectNative: () => {
          attempt += 1
          if (attempt === 1) {
            return mock.port
          }
          throw new Error('Browser runtime does not support connectNative.')
        },
        getLastRuntimeError: () => runtimeErr
      }
    )

    // First attempt connects then disconnects with host_not_found
    const p1 = bridge.getStatus('ext-1')
    mock.emitDisconnect()
    const status1 = await p1
    assert.equal(status1.connected, false)
    assert.equal(status1.errorCode, 'host_not_found')

    // Second attempt throws synchronously in connectNative; must NOT reuse stale host_not_found
    runtimeErr = undefined
    const status2 = await bridge.getStatus('ext-1')
    assert.equal(status2.connected, false)
    assert.equal(status2.errorCode, 'browser_unsupported')
    assert.match(status2.error || '', /does not support connectNative/)
  })

  it('gracefully disconnects port and fails pending RPCs on hostShutdown event, then reconnects on demand', async () => {
    let connectCount = 0
    let disconnectCalls = 0
    const mocks = [createMockPort(), createMockPort()]
    for (const m of mocks) {
      const origDisconnect = m.port.disconnect
      m.port.disconnect = () => {
        disconnectCalls += 1
        origDisconnect?.()
      }
    }

    const bridge = new NativeReaderBridge(
      {},
      {
        connectNative: () => mocks[connectCount++].port
      }
    )

    const inFlight = bridge.listOrSearchItems('all', '')
    assert.equal(connectCount, 1)
    assert.equal(mocks[0].posted.length, 1)

    mocks[0].emitMessage({ type: 'event', event: 'hostShutdown' })
    await assert.rejects(() => inFlight, /disconnected/i)
    assert.equal(disconnectCalls, 1)

    // Subsequent call reconnects lazily with a fresh port
    const p2 = bridge.getStatus('ext-1')
    assert.equal(connectCount, 2)
    const reqId = mocks[1].posted[0].id
    mocks[1].emitMessage({
      id: reqId,
      type: 'response',
      ok: true,
      version: '1.0.0',
      dbPath: 'C:\\relay.db',
      dbExists: true
    })
    const status = await p2
    assert.equal(status.connected, true)
  })

  it('fetches a single 50-item page via listOrSearchItemsPage with includeStats defaulting by offset', async () => {
    const mock = createMockPort()
    const stats = {
      total_items: 2000,
      pinned_items: 4,
      total_raw_bytes: 5_000_000,
      total_stored_bytes: 1_200_000
    }
    const origPost = mock.port.postMessage
    mock.port.postMessage = (msg: any) => {
      origPost(msg)
      queueMicrotask(() => {
        if (msg.offset === 0) {
          mock.emitMessage({
            id: msg.id,
            type: 'response',
            ok: true,
            dbPath: 'C:\\relay.db',
            items: [makeSummary('p0-1'), makeSummary('p0-2')],
            stats,
            totalMatched: 2000,
            hasMore: true,
            nextOffset: 2
          })
        } else {
          mock.emitMessage({
            id: msg.id,
            type: 'response',
            ok: true,
            dbPath: 'C:\\relay.db',
            items: [makeSummary('p1-1')],
            totalMatched: 2000,
            hasMore: false,
            nextOffset: 3
          })
        }
      })
    }

    const bridge = new NativeReaderBridge({}, { connectNative: () => mock.port })

    const page0 = await bridge.listOrSearchItemsPage({ kind: 'all', query: '' })
    assert.equal(mock.posted.length, 1)
    assert.equal(mock.posted[0].method, 'listItems')
    assert.equal(mock.posted[0].offset, 0)
    assert.equal(mock.posted[0].limit, NATIVE_SIDEPANEL_PAGE_LIMIT)
    assert.equal(mock.posted[0].includeStats, true)
    assert.equal(page0.totalMatched, 2000)
    assert.equal(page0.hasMore, true)
    assert.equal(page0.nextOffset, 2)
    assert.deepEqual(page0.stats, stats)

    const page1 = await bridge.listOrSearchItemsPage({ kind: 'text', query: '  alpha  ', offset: 2, limit: 50 })
    assert.equal(mock.posted.length, 2)
    assert.equal(mock.posted[1].method, 'searchItems')
    assert.equal(mock.posted[1].query, 'alpha')
    assert.equal(mock.posted[1].offset, 2)
    assert.equal(mock.posted[1].limit, 50)
    assert.equal(mock.posted[1].includeStats, false)
    assert.equal(page1.stats, undefined)
    assert.equal(page1.hasMore, false)
    assert.equal(page1.nextOffset, 3)
  })
})
