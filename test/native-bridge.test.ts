import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  NATIVE_HOST_NAME,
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
})
