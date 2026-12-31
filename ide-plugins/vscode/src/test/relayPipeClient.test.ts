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

test('pushToRelayWithAutoStart returns ENDPOINT_MISSING when no endpoint file exists', async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cliprelay-missing-'))
  try {
    const res = await pushToRelayWithAutoStart(
      { method: 'ingestText', text: 'hello' },
      { endpointPath: path.join(tmpDir, 'nope.json') }
    )
    assert.equal(res.ok, false)
    assert.equal(res.endpointMissing, true)
    assert.equal(res.errorCode, 'ENDPOINT_MISSING')
    assert.equal(res.errorDetail, undefined)
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true })
  }
})

test('pushToRelayWithAutoStart returns EXECUTABLE_NOT_FOUND when pipe is down and executable is missing', async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cliprelay-noexe-'))
  const pipeAddr = makeTestPipeAddress('noexe')
  const epFile = path.join(tmpDir, 'ingest-endpoint.json')
  fs.writeFileSync(
    epFile,
    JSON.stringify({
      protocolVersion: 1,
      pipeName: pipeAddr,
      exePath: path.join(tmpDir, 'does-not-exist'),
      pid: 9999
    }),
    'utf8'
  )

  try {
    const res = await pushToRelayWithAutoStart({ method: 'ingestText', text: 'hello' }, { endpointPath: epFile })
    assert.equal(res.ok, false)
    assert.equal(res.endpointMissing, true)
    assert.equal(res.errorCode, 'EXECUTABLE_NOT_FOUND')
    assert.equal(res.errorDetail, undefined)
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true })
  }
})

test('pushToRelayWithAutoStart returns SPAWN_FAILED with errorDetail when auto-launch throws', async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cliprelay-spawn-'))
  const pipeAddr = makeTestPipeAddress('spawnfail')
  const fakeExe = path.join(tmpDir, 'clip-relay-bin')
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

  try {
    const res = await pushToRelayWithAutoStart(
      { method: 'ingestText', text: 'hello' },
      {
        endpointPath: epFile,
        spawnApp: () => {
          throw new Error('EACCES permission denied')
        }
      }
    )
    assert.equal(res.ok, false)
    assert.equal(res.errorCode, 'SPAWN_FAILED')
    assert.equal(res.errorDetail, 'EACCES permission denied')
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true })
  }
})

test('pushToRelayWithAutoStart returns INGEST_FAILED and preserves server errorDetail', async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cliprelay-ingestfail-'))
  const pipeAddr = makeTestPipeAddress('ingestfail')
  const epFile = path.join(tmpDir, 'ingest-endpoint.json')
  fs.writeFileSync(
    epFile,
    JSON.stringify({
      protocolVersion: 1,
      pipeName: pipeAddr,
      exePath: '',
      pid: process.pid
    }),
    'utf8'
  )

  let responseError: string | undefined = 'database locked'
  const server = await startMockIngestServer(pipeAddr, () => ({
    ok: false,
    ...(responseError ? { error: responseError } : {})
  }))

  try {
    const withDetail = await pushToRelayWithAutoStart({ method: 'ingestText', text: 'hello' }, { endpointPath: epFile })
    assert.equal(withDetail.ok, false)
    assert.equal(withDetail.errorCode, 'INGEST_FAILED')
    assert.equal(withDetail.errorDetail, 'database locked')

    responseError = undefined
    const withoutDetail = await pushToRelayWithAutoStart(
      { method: 'ingestText', text: 'hello' },
      { endpointPath: epFile }
    )
    assert.equal(withoutDetail.ok, false)
    assert.equal(withoutDetail.errorCode, 'INGEST_FAILED')
    assert.equal(withoutDetail.errorDetail, undefined)
  } finally {
    await closeServer(server, pipeAddr)
    fs.rmSync(tmpDir, { recursive: true, force: true })
  }
})

test('pushToRelayWithAutoStart returns READY_TIMEOUT when auto-launched pipe never becomes ready', async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cliprelay-timeout-'))
  const pipeAddr = makeTestPipeAddress('timeout')
  const fakeExe = path.join(tmpDir, 'clip-relay-bin')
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

  try {
    const res = await pushToRelayWithAutoStart(
      { method: 'ingestText', text: 'hello' },
      {
        endpointPath: epFile,
        launchWaitMs: 90,
        pollIntervalMs: 25,
        spawnApp: () => {
          // do not start server
        }
      }
    )
    assert.equal(res.ok, false)
    assert.equal(res.autoLaunched, true)
    assert.equal(res.errorCode, 'READY_TIMEOUT')
    assert.equal(res.errorDetail, undefined)
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true })
  }
})

test('pushToRelayWithAutoStart returns TRANSPORT_ERROR when pipe returns malformed response', async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cliprelay-transport-'))
  const pipeAddr = makeTestPipeAddress('transport')
  const epFile = path.join(tmpDir, 'ingest-endpoint.json')
  fs.writeFileSync(
    epFile,
    JSON.stringify({
      protocolVersion: 1,
      pipeName: pipeAddr,
      exePath: '',
      pid: process.pid
    }),
    'utf8'
  )

  const server = await new Promise<net.Server>((resolve, reject) => {
    const s = net.createServer((socket) => {
      socket.once('data', () => {
        socket.end('not-valid-json\n', 'utf8')
      })
    })
    s.once('error', reject)
    s.listen(pipeAddr, () => resolve(s))
  })

  try {
    const res = await pushToRelayWithAutoStart({ method: 'ingestText', text: 'hello' }, { endpointPath: epFile })
    assert.equal(res.ok, false)
    assert.equal(res.errorCode, 'TRANSPORT_ERROR')
    assert.ok(res.errorDetail?.includes('Invalid ClipRelay pipe response'))
  } finally {
    await closeServer(server, pipeAddr)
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
