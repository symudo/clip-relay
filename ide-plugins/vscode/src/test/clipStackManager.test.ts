import assert from 'node:assert/strict'
import * as fsp from 'node:fs/promises'
import Module from 'node:module'
import * as net from 'node:net'
import * as os from 'node:os'
import * as path from 'node:path'
import { after, before, describe, it } from 'node:test'

interface MockUri {
  scheme: string
  fsPath: string
  path: string
  toString: () => string
}

interface MockQuickPickItem {
  label: string
  description?: string
  kind?: number
  clipId?: string
  action?: string
  buttons?: Array<{ iconPath: unknown; tooltip: string }>
}

interface MockQuickPick {
  title: string
  placeholder: string
  items: MockQuickPickItem[]
  selectedItems: MockQuickPickItem[]
  shown: boolean
  hidden: boolean
  disposed: boolean
  acceptListeners: Array<() => Promise<void> | void>
  hideListeners: Array<() => void>
  buttonListeners: Array<(e: { item: MockQuickPickItem }) => void>
  onDidAccept: (cb: () => Promise<void> | void) => { dispose: () => void }
  onDidHide: (cb: () => void) => { dispose: () => void }
  onDidTriggerItemButton: (cb: (e: { item: MockQuickPickItem }) => void) => { dispose: () => void }
  show: () => void
  hide: () => void
  dispose: () => void
}

function makeUri(fsPath: string): MockUri {
  const normalized = fsPath.replace(/\\/g, '/')
  return {
    scheme: 'file',
    fsPath,
    path: normalized,
    toString: () => `file://${normalized}`
  }
}

const FileType = {
  Unknown: 0,
  File: 1,
  Directory: 2,
  SymbolicLink: 64
} as const

const QuickPickItemKind = {
  Separator: -1,
  Default: 0
} as const

function flushMicrotasks(): Promise<void> {
  return new Promise((resolve) => setImmediate(resolve))
}

function makeTestPipeAddress(tag: string, pipeDir: string): string {
  const uniq = `${process.pid}_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`
  if (process.platform === 'win32') {
    return `\\\\.\\pipe\\cliprelay_vscode_stack_test_${tag}_${uniq}`
  }
  return path.join(pipeDir, 'relay.sock')
}

describe('VS Code Clip Stack manager actions and export Clear Stack notifications', () => {
  const registeredCommands = new Map<string, (...args: any[]) => Promise<void> | void>()
  const executedCommands: string[] = []
  let interceptExecuteCommand = false

  const infoMessages: Array<{ message: string; buttons: string[] }> = []
  const warningMessages: Array<{ message: string; buttons: string[] }> = []
  let nextInfoChoice: string | undefined
  let nextWarningChoice: string | undefined

  let latestQuickPick: MockQuickPick | undefined
  const statusBarItem = {
    text: '',
    tooltip: '',
    command: '',
    visible: false,
    show() {
      this.visible = true
    },
    hide() {
      this.visible = false
    },
    dispose() {}
  }

  let clipboardText = ''
  let tempRoot = ''
  let workspaceRoot = ''
  let configRoot = ''
  let originalXdgConfigHome: string | undefined
  let originalAppData: string | undefined
  let originalLoad: any
  let extensionModule: { activate: (ctx: any) => void; deactivate: () => void } | undefined

  before(async () => {
    tempRoot = await fsp.mkdtemp(path.join(os.tmpdir(), 'clip-relay-stack-mgr-test-'))
    workspaceRoot = path.join(tempRoot, 'workspace')
    configRoot = path.join(tempRoot, process.platform === 'win32' ? 'appdata' : 'xdg-config')
    await fsp.mkdir(workspaceRoot, { recursive: true })
    await fsp.mkdir(configRoot, { recursive: true })

    originalXdgConfigHome = process.env.XDG_CONFIG_HOME
    originalAppData = process.env.APPDATA
    process.env.XDG_CONFIG_HOME = configRoot
    process.env.APPDATA = configRoot

    const getWorkspaceFolder = (uri: MockUri) => {
      const rel = path.relative(workspaceRoot, uri.fsPath)
      if (!rel || (!rel.startsWith('..') && !path.isAbsolute(rel))) {
        return {
          name: path.basename(workspaceRoot),
          index: 0,
          uri: makeUri(workspaceRoot)
        }
      }
      return undefined
    }

    const mockVscode = {
      FileType,
      QuickPickItemKind,
      StatusBarAlignment: { Left: 1, Right: 2 },
      ProgressLocation: { Notification: 15 },
      ThemeIcon: class ThemeIcon {
        constructor(public readonly id: string) {}
      },
      Uri: {
        file: makeUri,
        joinPath: (base: MockUri, ...segments: string[]) => makeUri(path.join(base.fsPath, ...segments))
      },
      l10n: {
        t: (msg: string, ...args: unknown[]) => msg.replace(/\{(\d+)\}/g, (_m, idx) => String(args[Number(idx)] ?? ''))
      },
      env: {
        clipboard: {
          writeText: async (text: string) => {
            clipboardText = text
          }
        }
      },
      commands: {
        registerCommand: (id: string, cb: (...args: any[]) => Promise<void> | void) => {
          registeredCommands.set(id, cb)
          return { dispose: () => {} }
        },
        executeCommand: async (id: string, ...args: any[]) => {
          executedCommands.push(id)
          if (interceptExecuteCommand) {
            return
          }
          const cb = registeredCommands.get(id)
          if (cb) {
            await cb(...args)
          }
        }
      },
      window: {
        activeTextEditor: undefined,
        createStatusBarItem: () => statusBarItem,
        createQuickPick: (): MockQuickPick => {
          const qp: MockQuickPick = {
            title: '',
            placeholder: '',
            items: [],
            selectedItems: [],
            shown: false,
            hidden: false,
            disposed: false,
            acceptListeners: [],
            hideListeners: [],
            buttonListeners: [],
            onDidAccept(cb) {
              this.acceptListeners.push(cb)
              return { dispose: () => {} }
            },
            onDidHide(cb) {
              this.hideListeners.push(cb)
              return { dispose: () => {} }
            },
            onDidTriggerItemButton(cb) {
              this.buttonListeners.push(cb)
              return { dispose: () => {} }
            },
            show() {
              this.shown = true
            },
            hide() {
              this.hidden = true
              for (const cb of this.hideListeners) cb()
            },
            dispose() {
              this.disposed = true
            }
          }
          latestQuickPick = qp
          return qp
        },
        withProgress: async (_opts: unknown, task: (progress: any, token: any) => Promise<any>) => {
          const progress = { report: () => {} }
          const token = { isCancellationRequested: false }
          return task(progress, token)
        },
        showInformationMessage: async (message: string, ...buttons: string[]) => {
          infoMessages.push({ message, buttons })
          const choice = nextInfoChoice
          nextInfoChoice = undefined
          return choice
        },
        showWarningMessage: async (message: string, ...buttons: string[]) => {
          warningMessages.push({ message, buttons })
          const choice = nextWarningChoice
          nextWarningChoice = undefined
          return choice
        },
        showErrorMessage: async () => undefined,
        showQuickPick: async () => undefined
      },
      workspace: {
        name: 'workspace',
        get workspaceFolders() {
          return [{ name: path.basename(workspaceRoot), index: 0, uri: makeUri(workspaceRoot) }]
        },
        textDocuments: [],
        getWorkspaceFolder,
        asRelativePath: (uri: MockUri) => path.relative(workspaceRoot, uri.fsPath).replace(/\\/g, '/'),
        getConfiguration: () => ({
          get: (_key: string, defaultValue?: unknown) => defaultValue,
          inspect: () => undefined
        }),
        fs: {
          stat: async (uri: MockUri) => {
            const st = await fsp.lstat(uri.fsPath)
            const type = st.isDirectory() ? FileType.Directory : st.isFile() ? FileType.File : FileType.Unknown
            return { type, size: st.size }
          },
          readDirectory: async (uri: MockUri): Promise<[string, number][]> => {
            const entries = await fsp.readdir(uri.fsPath, { withFileTypes: true })
            return entries.map((ent) => [
              ent.name,
              ent.isDirectory() ? FileType.Directory : ent.isFile() ? FileType.File : FileType.Unknown
            ])
          },
          readFile: async (uri: MockUri) => new Uint8Array(await fsp.readFile(uri.fsPath))
        }
      }
    }

    const modAny = Module as any
    originalLoad = modAny._load
    modAny._load = function (request: string, parent: unknown, isMain: boolean) {
      if (request === 'vscode') {
        return mockVscode
      }
      return originalLoad.call(this, request, parent, isMain)
    }

    extensionModule = require('../extension')
    extensionModule?.activate({ subscriptions: [] })
  })

  after(async () => {
    extensionModule?.deactivate()
    if (originalLoad) {
      ;(Module as any)._load = originalLoad
    }
    if (originalXdgConfigHome === undefined) {
      delete process.env.XDG_CONFIG_HOME
    } else {
      process.env.XDG_CONFIG_HOME = originalXdgConfigHome
    }
    if (originalAppData === undefined) {
      delete process.env.APPDATA
    } else {
      process.env.APPDATA = originalAppData
    }
    if (tempRoot) {
      await fsp.rm(tempRoot, { recursive: true, force: true })
    }
  })

  async function resetStackWithSampleFile(fileName = 'sample.ts', content = 'export const sample = 1;\n') {
    const clearCmd = registeredCommands.get('copy-code-with-path.clearStack')
    assert.ok(clearCmd)
    await clearCmd()
    infoMessages.length = 0
    warningMessages.length = 0
    executedCommands.length = 0
    clipboardText = ''

    const filePath = path.join(workspaceRoot, fileName)
    await fsp.writeFile(filePath, content, 'utf8')
    const addCmd = registeredCommands.get('copy-code-with-path.addToStack')
    assert.ok(addCmd)
    await addCmd(makeUri(filePath))
    infoMessages.length = 0
    warningMessages.length = 0
    return filePath
  }

  it('orders QuickPick top actions consistently, updates status bar tooltip, and dispatches each action', async () => {
    await resetStackWithSampleFile('order.ts')

    assert.equal(statusBarItem.visible, true)
    assert.equal(statusBarItem.command, 'copy-code-with-path.manageStack')
    assert.equal(statusBarItem.tooltip, 'Clip Stack contains 1 item(s). Click to manage, send, or export.')

    const manageCmd = registeredCommands.get('copy-code-with-path.manageStack')
    assert.ok(manageCmd)

    interceptExecuteCommand = true
    try {
      await manageCmd()
      assert.ok(latestQuickPick, 'manageStack should open a QuickPick')
      assert.equal(latestQuickPick.shown, true)

      const topActions = latestQuickPick.items.slice(0, 4)
      assert.deepEqual(
        topActions.map((item) => item.action),
        ['sendToRelay', 'copyAsArchive', 'copy', 'clear']
      )
      assert.equal(topActions[0].label, '$(send) Send Clip Stack Directly to ClipRelay')
      assert.equal(topActions[1].label, '$(file-zip) Copy Clip Stack as Full Archive (with Images/Binaries)')
      assert.equal(topActions[2].label, '$(copy) Copy All Stack Content to Clipboard')
      assert.equal(topActions[3].label, '$(trash) Clear Entire Clip Stack')
      assert.equal(latestQuickPick.items[4].kind, QuickPickItemKind.Separator)
      assert.ok(latestQuickPick.items[5].clipId, 'staged item should appear below the separator')
      assert.equal(latestQuickPick.items[5].buttons?.length, 1, 'staged item should retain remove button')

      const expectedCommandByAction: Array<[string, string]> = [
        ['sendToRelay', 'copy-code-with-path.sendStackToRelay'],
        ['copyAsArchive', 'copy-code-with-path.copyStackAsArchive'],
        ['copy', 'copy-code-with-path.copyStack'],
        ['clear', 'copy-code-with-path.clearStack']
      ]

      for (const [action, expectedCommand] of expectedCommandByAction) {
        executedCommands.length = 0
        await manageCmd()
        assert.ok(latestQuickPick)
        const targetItem = latestQuickPick.items.find((item) => item.action === action)
        assert.ok(targetItem, `QuickPick should contain action ${action}`)
        latestQuickPick.selectedItems = [targetItem]
        for (const listener of latestQuickPick.acceptListeners) {
          await listener()
        }
        assert.deepEqual(executedCommands, [expectedCommand])
      }
    } finally {
      interceptExecuteCommand = false
    }
  })

  it('attaches a working Clear Stack button to copyStackAsArchive success notification without auto-clearing', async () => {
    await resetStackWithSampleFile('archive.ts', 'export const archived = true;\n')
    const archiveCmd = registeredCommands.get('copy-code-with-path.copyStackAsArchive')
    assert.ok(archiveCmd)

    // Dismiss notification -> stack remains intact
    nextInfoChoice = undefined
    await archiveCmd()
    await flushMicrotasks()

    assert.ok(clipboardText.length > 0, 'archive envelope should be copied to clipboard')
    assert.equal(infoMessages.length, 1)
    assert.deepEqual(infoMessages[0].buttons, ['Clear Stack'])
    assert.equal(statusBarItem.visible, true, 'stack should not auto-clear when notification is dismissed')

    // Click Clear Stack -> stack is cleared and confirmation toast is shown
    infoMessages.length = 0
    nextInfoChoice = 'Clear Stack'
    await archiveCmd()
    await flushMicrotasks()

    assert.equal(statusBarItem.visible, false, 'status bar should hide after clearing stack')
    assert.equal(infoMessages.length, 2)
    assert.deepEqual(infoMessages[0].buttons, ['Clear Stack'])
    assert.equal(infoMessages[1].message, 'Cleared clip stack.')
  })

  it('attaches Clear Stack button to sendStackToRelay success notification and preserves fallback on failure', async () => {
    const pipeDir = path.join(tempRoot, 'pipe')
    if (process.platform !== 'win32') {
      await fsp.mkdir(pipeDir, { recursive: true })
    }
    const pipePath = makeTestPipeAddress('send_stack', pipeDir)
    const endpointBase = process.platform === 'win32' ? (process.env.APPDATA ?? configRoot) : configRoot
    const endpointDir = path.join(endpointBase, 'clip-relay')
    await fsp.mkdir(endpointDir, { recursive: true })
    const endpointPath = path.join(endpointDir, 'ingest-endpoint.json')

    let receivedRequests = 0
    const server = net.createServer((socket) => {
      let buf = ''
      socket.on('data', (chunk) => {
        buf += chunk.toString('utf8')
        if (buf.includes('\n')) {
          receivedRequests += 1
          socket.end(
            `${JSON.stringify({
              ok: true,
              title: 'clip_stack_1_items',
              fileCount: 1,
              totalBytes: 42
            })}\n`
          )
        }
      })
    })

    await new Promise<void>((resolve) => server.listen(pipePath, resolve))
    try {
      await fsp.writeFile(endpointPath, JSON.stringify({ protocolVersion: 1, pipeName: pipePath, exePath: '' }), 'utf8')

      await resetStackWithSampleFile('relay.ts', 'export const relayed = 42;\n')
      const sendCmd = registeredCommands.get('copy-code-with-path.sendStackToRelay')
      assert.ok(sendCmd)

      // Dismiss notification -> stack remains intact
      nextInfoChoice = undefined
      await sendCmd()
      await flushMicrotasks()

      assert.equal(receivedRequests, 1)
      assert.equal(infoMessages.length, 1)
      assert.deepEqual(infoMessages[0].buttons, ['Clear Stack'])
      assert.equal(statusBarItem.visible, true, 'stack should not auto-clear on direct send')

      // Click Clear Stack -> stack is cleared and confirmation toast is shown
      infoMessages.length = 0
      nextInfoChoice = 'Clear Stack'
      await sendCmd()
      await flushMicrotasks()

      assert.equal(receivedRequests, 2)
      assert.equal(statusBarItem.visible, false, 'status bar should hide after clicking Clear Stack')
      assert.equal(infoMessages.length, 2)
      assert.deepEqual(infoMessages[0].buttons, ['Clear Stack'])
      assert.equal(infoMessages[1].message, 'Cleared clip stack.')
    } finally {
      await new Promise<void>((resolve) => server.close(() => resolve()))
      if (process.platform !== 'win32') {
        await fsp.rm(pipePath, { force: true })
      }
      await fsp.rm(endpointPath, { force: true })
    }

    // Failure path: endpoint missing -> keeps clipboard fallback button and preserves stack
    await resetStackWithSampleFile('fallback.ts', 'export const fallback = true;\n')
    const sendCmd = registeredCommands.get('copy-code-with-path.sendStackToRelay')
    assert.ok(sendCmd)

    nextWarningChoice = undefined
    await sendCmd()
    await flushMicrotasks()

    assert.equal(warningMessages.length, 1)
    assert.deepEqual(warningMessages[0].buttons, ['Copy Archive to Clipboard Instead'])
    assert.equal(statusBarItem.visible, true, 'failed send must not clear the stack')
  })

  it('keeps copyStack Clear Stack notification callback working', async () => {
    await resetStackWithSampleFile('markdown.ts', 'export const md = 1;\n')
    const copyCmd = registeredCommands.get('copy-code-with-path.copyStack')
    assert.ok(copyCmd)

    nextInfoChoice = 'Clear Stack'
    await copyCmd()
    await flushMicrotasks()

    assert.equal(statusBarItem.visible, false)
    assert.equal(infoMessages.length, 2)
    assert.deepEqual(infoMessages[0].buttons, ['Clear Stack'])
    assert.equal(infoMessages[1].message, 'Cleared clip stack.')
  })
})
