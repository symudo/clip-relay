import { spawn } from 'node:child_process'
import * as fs from 'node:fs'
import * as net from 'node:net'
import * as os from 'node:os'
import * as path from 'node:path'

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

export interface PushToRelayResult {
  ok: boolean
  autoLaunched?: boolean
  endpointMissing?: boolean
  response?: IngestPipeResponse
  error?: string
}

export interface PushToRelayOptions {
  endpointPath?: string
  timeoutMs?: number
  launchWaitMs?: number
  pollIntervalMs?: number
  spawnApp?: (exePath: string) => void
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
      buffer += typeof chunk === 'string' ? chunk : chunk.toString('utf8')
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

function defaultSpawnDetached(exePath: string): void {
  const child = spawn(exePath, ['--tray'], {
    detached: true,
    stdio: 'ignore',
    windowsHide: true
  })
  child.unref()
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
      error: '未找到 ClipRelay 主程序端点（请先启动一次 clip-relay.exe）'
    }
  }

  try {
    const response = await sendIngestPipeRequest(endpoint.pipeName, request, timeoutMs)
    if (response.ok) {
      return { ok: true, autoLaunched: false, response }
    }
    return { ok: false, response, error: response.error || 'ClipRelay 返回入库失败' }
  } catch (err) {
    if (!isPipeUnavailableError(err)) {
      return { ok: false, error: err instanceof Error ? err.message : String(err) }
    }
  }

  // Main app is not currently running: try silent auto-launch into system tray if exePath exists
  if (!endpoint.exePath || !fs.existsSync(endpoint.exePath)) {
    return {
      ok: false,
      endpointMissing: true,
      error: 'ClipRelay 主程序未运行且未找到可执行文件路径'
    }
  }

  try {
    spawnApp(endpoint.exePath)
  } catch (err) {
    return {
      ok: false,
      error: `自动启动 ClipRelay 失败: ${err instanceof Error ? err.message : String(err)}`
    }
  }

  const deadline = Date.now() + launchWaitMs
  while (Date.now() < deadline) {
    await sleep(pollIntervalMs)
    const latest = loadIngestEndpoint(endpointPath) ?? endpoint
    try {
      const pong = await sendIngestPipeRequest(latest.pipeName, { method: 'ping' }, 1500)
      if (pong.ok) {
        const response = await sendIngestPipeRequest(latest.pipeName, request, timeoutMs)
        if (response.ok) {
          return { ok: true, autoLaunched: true, response }
        }
        return { ok: false, autoLaunched: true, response, error: response.error || 'ClipRelay 返回入库失败' }
      }
    } catch {
      // keep polling until deadline
    }
  }

  return {
    ok: false,
    autoLaunched: true,
    error: '已尝试启动 ClipRelay 主程序，但等待管道就绪超时'
  }
}
