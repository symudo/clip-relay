import assert from 'node:assert/strict'
import * as fs from 'node:fs'
import * as net from 'node:net'
import * as os from 'node:os'
import * as path from 'node:path'
import test from 'node:test'
import {
  type IngestPipeRequest,
  loadIngestEndpoint,
  pushToRelayWithAutoStart,
  sendIngestPipeRequest
} from '../relayPipeClient'

function makeTestPipeAddress(tag: string): string {
  const uniq = `${process.pid}_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`
  if (process.platform === 'win32') {
    return `\\\\.\\pipe\\cliprelay_vscode_test_${tag}_${uniq}`
  }
  return path.join(os.tmpdir(), `cliprelay_vscode_test_${tag}_${uniq}.sock`)
}

function startMockIngestServer(
  pipeAddr: string,
  handler: (req: IngestPipeRequest) => Record<string, unknown>
): Promise<net.Server> {
  return new Promise((resolve, reject) => {
    const server = net.createServer((socket) => {
      let buf = ''
      socket.on('data', (chunk) => {
        buf += chunk.toString('utf8')
        const nl = buf.indexOf('\n')
        if (nl !== -1) {
          const line = buf.slice(0, nl).trim()
          const req = JSON.parse(line) as IngestPipeRequest
          const resp = req.method === 'ping' ? { ok: true, protocolVersion: 1, pid: process.pid } : handler(req)
          socket.end(`${JSON.stringify(resp)}\n`, 'utf8')
        }
      })
    })
    server.once('error', reject)
    server.listen(pipeAddr, () => resolve(server))
  })
}

function closeServer(server: net.Server, pipeAddr: string): Promise<void> {
  return new Promise((resolve) => {
    server.close(() => {
      if (process.platform !== 'win32') {
        try {
          fs.unlinkSync(pipeAddr)
        } catch {
          // ignore
        }
      }
      resolve()
    })
  })
}

test('loadIngestEndpoint parses valid endpoint JSON and returns null on missing/invalid files', () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cliprelay-ep-'))
  try {
    const epFile = path.join(tmpDir, 'ingest-endpoint.json')
    assert.equal(loadIngestEndpoint(epFile), null)

    fs.writeFileSync(epFile, '{"bad":true}', 'utf8')
    assert.equal(loadIngestEndpoint(epFile), null)

    fs.writeFileSync(
      epFile,
      JSON.stringify({
        protocolVersion: 1,
        pipeName: '\\\\.\\pipe\\ClipRelay_Ingest_v1_S-1-5-21-1-2-3-1001',
        exePath: 'C:\\Tools\\clip-relay.exe',
        pid: 1234
      }),
      'utf8'
    )
    const loaded = loadIngestEndpoint(epFile)
    assert.deepEqual(loaded, {
      protocolVersion: 1,
      pipeName: '\\\\.\\pipe\\ClipRelay_Ingest_v1_S-1-5-21-1-2-3-1001',
      exePath: 'C:\\Tools\\clip-relay.exe',
      pid: 1234
    })
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true })
  }
})

test('sendIngestPipeRequest sends NDJSON and receives stored metadata response', async () => {
  const pipeAddr = makeTestPipeAddress('direct')
  const received: IngestPipeRequest[] = []
  const server = await startMockIngestServer(pipeAddr, (req) => {
    received.push(req)
    return {
      ok: true,
      itemId: 'item-42',
      title: 'project.zip',
      fileCount: 3,
      totalBytes: 2048,
      estimatedTokens: 512
    }
  })

  try {
    const resp = await sendIngestPipeRequest(pipeAddr, {
      method: 'ingestPaths',
      paths: ['/workspace/src/main.ts'],
      dirtyOverrides: { '/workspace/src/main.ts': 'console.log("unsaved")' },
      title: 'project',
      source: 'VS Code'
    })
    assert.equal(resp.ok, true)
    assert.equal(resp.itemId, 'item-42')
    assert.equal(resp.fileCount, 3)
    assert.equal(resp.estimatedTokens, 512)
    assert.equal(received.length, 1)
    assert.equal(received[0].method, 'ingestPaths')
  } finally {
    await closeServer(server, pipeAddr)
  }
})

test('pushToRelayWithAutoStart returns endpointMissing when no endpoint file exists', async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cliprelay-missing-'))
  try {
    const res = await pushToRelayWithAutoStart(
      { method: 'ingestText', text: 'hello' },
      { endpointPath: path.join(tmpDir, 'nope.json') }
    )
    assert.equal(res.ok, false)
    assert.equal(res.endpointMissing, true)
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true })
  }
})

test('pushToRelayWithAutoStart silently launches app and retries once pipe becomes ready', async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cliprelay-auto-'))
  const pipeAddr = makeTestPipeAddress('autolaunch')
  const fakeExe = path.join(tmpDir, 'clip-relay.exe')
  const epFile = path.join(tmpDir, 'ingest-endpoint.json')
  fs.writeFileSync(fakeExe, 'stub', 'utf8')
  fs.writeFileSync(
    epFile,
    JSON.stringify({
      protocolVersion: 1,
      pipeName: pipeAddr,
      exePath: fakeExe,
      pid: 9999
    }),
    'utf8'
  )

  let server: net.Server | null = null
  let spawnedExe = ''

  try {
    const res = await pushToRelayWithAutoStart(
      { method: 'ingestText', text: 'const x = 1', title: 'snippet.ts', source: 'VS Code' },
      {
        endpointPath: epFile,
        launchWaitMs: 3000,
        pollIntervalMs: 40,
        spawnApp: (exe) => {
          spawnedExe = exe
          setTimeout(() => {
            void startMockIngestServer(pipeAddr, () => ({
              ok: true,
              itemId: 'auto-1',
              title: 'snippet.ts',
              fileCount: 1,
              totalBytes: 11,
              estimatedTokens: 4
            })).then((s) => {
              server = s
            })
          }, 80)
        }
      }
    )

    assert.equal(spawnedExe, fakeExe)
    assert.equal(res.ok, true)
    assert.equal(res.autoLaunched, true)
    assert.equal(res.response?.itemId, 'auto-1')
  } finally {
    if (server) {
      await closeServer(server, pipeAddr)
    }
    fs.rmSync(tmpDir, { recursive: true, force: true })
  }
})
