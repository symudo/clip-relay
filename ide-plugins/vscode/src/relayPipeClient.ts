import { spawn } from 'node:child_process'
import * as fs from 'node:fs'
import * as net from 'node:net'
import * as os from 'node:os'
import * as path from 'node:path'
import { StringDecoder } from 'node:string_decoder'

export interface IngestEndpointInfo {
  protocolVersion: number
  pipeName: string
  exePath: string
  pid?: number
}

export interface IngestPipeEntry {
  relativePath: string
  contentUtf8?: string
  contentBase64?: string
}

export type IngestPipeRequest =
  | { method: 'ping' }
  | {
      method: 'ingestPaths'
      paths: string[]
      dirtyOverrides?: Record<string, string>
      title?: string
      source?: string
    }
  | {
      method: 'ingestText'
      text: string
      title?: string
      source?: string
    }
  | {
      method: 'ingestEntries'
      title: string
      entries: IngestPipeEntry[]
      source?: string
    }

export interface IngestPipeResponse {
  ok: boolean
  error?: string
  protocolVersion?: number
  pid?: number
  itemId?: string
  title?: string
  fileCount?: number
  totalBytes?: number
  estimatedTokens?: number
}

export type RelayPipeErrorCode =
  'ENDPOINT_MISSING' | 'EXECUTABLE_NOT_FOUND' | 'SPAWN_FAILED' | 'INGEST_FAILED' | 'READY_TIMEOUT' | 'TRANSPORT_ERROR'

export const RELAY_PIPE_ERROR_CODES: readonly RelayPipeErrorCode[] = [
  'ENDPOINT_MISSING',
  'EXECUTABLE_NOT_FOUND',
  'SPAWN_FAILED',
  'INGEST_FAILED',
  'READY_TIMEOUT',
  'TRANSPORT_ERROR'
] as const

export interface PushToRelayResult {
  ok: boolean
  autoLaunched?: boolean
  endpointMissing?: boolean
  response?: IngestPipeResponse
  errorCode?: RelayPipeErrorCode
  errorDetail?: string
}

export interface PushToRelayOptions {
  endpointPath?: string
  timeoutMs?: number
  launchWaitMs?: number
  pollIntervalMs?: number
  spawnApp?: (exePath: string) => void | Promise<void>
}

export function defaultIngestEndpointPath(
  platform: NodeJS.Platform = process.platform,
  env: NodeJS.ProcessEnv = process.env
): string {
  if (platform === 'win32') {
    const appData = env.APPDATA || path.join(os.homedir(), 'AppData', 'Roaming')
    return path.join(appData, 'clip-relay', 'ingest-endpoint.json')
  }
  const xdg = env.XDG_CONFIG_HOME || path.join(os.homedir(), '.config')
  return path.join(xdg, 'clip-relay', 'ingest-endpoint.json')
}

export function loadIngestEndpoint(endpointPath: string = defaultIngestEndpointPath()): IngestEndpointInfo | null {
  try {
    const raw = fs.readFileSync(endpointPath, 'utf8')
    const parsed = JSON.parse(raw) as Partial<IngestEndpointInfo>
    if (!parsed || typeof parsed.pipeName !== 'string' || !parsed.pipeName.trim()) {
      return null
    }
    return {
      protocolVersion: typeof parsed.protocolVersion === 'number' ? parsed.protocolVersion : 1,
      pipeName: parsed.pipeName.trim(),
      exePath: typeof parsed.exePath === 'string' ? parsed.exePath.trim() : '',
      pid: typeof parsed.pid === 'number' ? parsed.pid : undefined
    }
  } catch {
    return null
  }
}

export function sendIngestPipeRequest(
  pipeName: string,
  request: IngestPipeRequest,
  timeoutMs = 30_000
): Promise<IngestPipeResponse> {
  return new Promise((resolve, reject) => {
    let settled = false
    let buffer = ''
    const decoder = new StringDecoder('utf8')
    const socket = net.createConnection(pipeName)

    const timer = setTimeout(() => {
      if (settled) return
      settled = true
      socket.destroy()
      reject(new Error('CONNECT_TIMEOUT'))
    }, timeoutMs)

    const finishOk = (resp: IngestPipeResponse) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      socket.end()
      resolve(resp)
    }

    const finishErr = (err: Error) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      socket.destroy()
      reject(err)
    }

    socket.once('connect', () => {
      try {
        socket.write(`${JSON.stringify(request)}\n`, 'utf8')
      } catch (err) {
        finishErr(err instanceof Error ? err : new Error(String(err)))
      }
    })

    socket.on('data', (chunk: Buffer | string) => {
      if (settled) return
      buffer += typeof chunk === 'string' ? chunk : decoder.write(chunk)
      const nl = buffer.indexOf('\n')
      if (nl !== -1) {
        const line = buffer.slice(0, nl).trim()
        try {
          finishOk(JSON.parse(line) as IngestPipeResponse)
        } catch (err) {
          finishErr(new Error(`Invalid ClipRelay pipe response: ${String(err)}`))
        }
      }
    })

    socket.once('end', () => {
      if (settled) return
      buffer += decoder.end()
      const trimmed = buffer.trim()
      if (trimmed) {
        try {
          finishOk(JSON.parse(trimmed) as IngestPipeResponse)
          return
        } catch (err) {
          finishErr(new Error(`Invalid ClipRelay pipe response: ${String(err)}`))
          return
        }
      }
      finishErr(new Error('PIPE_EOF'))
    })

    socket.once('error', (err) => {
      finishErr(err)
    })
  })
}

function isPipeUnavailableError(err: unknown): boolean {
  const code = (err as NodeJS.ErrnoException | undefined)?.code
  return code === 'ENOENT' || code === 'ECONNREFUSED' || code === 'EPIPE' || code === 'ENOEXEC'
}

function isExistingFile(filePath: string): boolean {
  if (!filePath) return false
  try {
    return fs.statSync(filePath).isFile()
  } catch {
    return false
  }
}

function defaultSpawnDetached(exePath: string): Promise<void> {
  return new Promise((resolve, reject) => {
    let settled = false
    const child = spawn(exePath, ['--tray'], {
      detached: true,
      stdio: 'ignore',
      windowsHide: true
    })

    child.on('error', (err) => {
      if (settled) return
      settled = true
      reject(err)
    })

    child.once('spawn', () => {
      if (settled) return
      settled = true
      child.unref()
      resolve()
    })
  })
}

export interface BuildIngestRequestOptions<TUri> {
  fileTargets: TUri[]
  untitledEntries: IngestPipeEntry[]
  getFilePath: (uri: TUri) => string
  getDirtyOverrides: () => Record<string, string>
  collectMixedFileEntries: (fileTargets: TUri[]) => Promise<IngestPipeEntry[]>
  workspaceName?: string
  source?: string
}

export async function buildIngestRequestFromTargets<TUri>(
  options: BuildIngestRequestOptions<TUri>
): Promise<IngestPipeRequest | null> {
  const {
    fileTargets,
    untitledEntries,
    getFilePath,
    getDirtyOverrides,
    collectMixedFileEntries,
    workspaceName,
    source = 'VS Code'
  } = options

  if (fileTargets.length > 0 && untitledEntries.length === 0) {
    const filePaths = fileTargets.map(getFilePath)
    const inferredTitle =
      filePaths.length === 1 ? path.basename(filePaths[0]) : workspaceName || `vscode_${filePaths.length}_items`
    return {
      method: 'ingestPaths',
      paths: filePaths,
      dirtyOverrides: getDirtyOverrides(),
      title: inferredTitle,
      source
    }
  }

  if (fileTargets.length > 0 && untitledEntries.length > 0) {
    const diskEntries = await collectMixedFileEntries(fileTargets)
    const mergedEntries = [...diskEntries, ...untitledEntries]
    if (mergedEntries.length === 0) return null
    return {
      method: 'ingestEntries',
      title: workspaceName || `vscode_${mergedEntries.length}_items`,
      entries: mergedEntries,
      source
    }
  }

  if (untitledEntries.length > 0) {
    return {
      method: 'ingestEntries',
      title: untitledEntries.length === 1 ? untitledEntries[0].relativePath : 'vscode_untitled',
      entries: untitledEntries,
      source
    }
  }

  return null
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

export async function pushToRelayWithAutoStart(
  request: IngestPipeRequest,
  options: PushToRelayOptions = {}
): Promise<PushToRelayResult> {
  const endpointPath = options.endpointPath ?? defaultIngestEndpointPath()
  const timeoutMs = options.timeoutMs ?? 30_000
  const launchWaitMs = options.launchWaitMs ?? 4500
  const pollIntervalMs = options.pollIntervalMs ?? 150
  const spawnApp = options.spawnApp ?? defaultSpawnDetached

  const endpoint = loadIngestEndpoint(endpointPath)
  if (!endpoint) {
    return {
      ok: false,
      endpointMissing: true,
      errorCode: 'ENDPOINT_MISSING'
    }
  }

  try {
    const response = await sendIngestPipeRequest(endpoint.pipeName, request, timeoutMs)
    if (response.ok) {
      return { ok: true, autoLaunched: false, response }
    }
    return {
      ok: false,
      response,
      errorCode: 'INGEST_FAILED',
      errorDetail: response.error?.trim() ? response.error : undefined
    }
  } catch (err) {
    if (!isPipeUnavailableError(err)) {
      return {
        ok: false,
        errorCode: 'TRANSPORT_ERROR',
        errorDetail: err instanceof Error ? err.message : String(err)
      }
    }
  }

  // Main app is not currently running: try silent auto-launch into system tray if exePath exists
  if (!isExistingFile(endpoint.exePath)) {
    return {
      ok: false,
      endpointMissing: true,
      errorCode: 'EXECUTABLE_NOT_FOUND'
    }
  }

  try {
    await spawnApp(endpoint.exePath)
  } catch (err) {
    return {
      ok: false,
      errorCode: 'SPAWN_FAILED',
      errorDetail: err instanceof Error ? err.message : String(err)
    }
  }

  const deadline = Date.now() + launchWaitMs
  let readyPipeName: string | null = null
  while (Date.now() < deadline) {
    await sleep(pollIntervalMs)
    const latest = loadIngestEndpoint(endpointPath) ?? endpoint
    try {
      const pong = await sendIngestPipeRequest(latest.pipeName, { method: 'ping' }, 1500)
      if (pong.ok) {
        readyPipeName = latest.pipeName
        break
      }
    } catch {
      // keep polling until deadline
    }
  }

  if (!readyPipeName) {
    return {
      ok: false,
      autoLaunched: true,
      errorCode: 'READY_TIMEOUT'
    }
  }

  try {
    const response = await sendIngestPipeRequest(readyPipeName, request, timeoutMs)
    if (response.ok) {
      return { ok: true, autoLaunched: true, response }
    }
    return {
      ok: false,
      autoLaunched: true,
      response,
      errorCode: 'INGEST_FAILED',
      errorDetail: response.error?.trim() ? response.error : undefined
    }
  } catch (err) {
    return {
      ok: false,
      autoLaunched: true,
      errorCode: 'TRANSPORT_ERROR',
      errorDetail: err instanceof Error ? err.message : String(err)
    }
  }
}
