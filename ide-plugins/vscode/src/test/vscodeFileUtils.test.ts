import assert from 'node:assert'
import * as fsp from 'node:fs/promises'
import Module from 'node:module'
import * as os from 'node:os'
import * as path from 'node:path'
import { after, before, beforeEach, describe, it } from 'node:test'
import * as zlib from 'node:zlib'
import { decodeSinglePartArchive } from '../../../../protocol/ts/archiveEnvelope'
import { readZipArchive } from '../../../../protocol/ts/zipReader'

interface MockUri {
  scheme: string
  fsPath: string
  path: string
  toString: () => string
}

interface MockTextDocument {
  uri: MockUri
  languageId: string
  isDirty: boolean
  getText: () => string
}

function makeUri(fsPath: string, scheme = 'file', uriString?: string): MockUri {
  const normalized = fsPath.replace(/\\/g, '/')
  return {
    scheme,
    fsPath,
    path: normalized,
    toString: () => uriString ?? `${scheme}://${normalized}`
  }
}

const FileType = {
  Unknown: 0,
  File: 1,
  Directory: 2,
  SymbolicLink: 64
} as const

const nodeInflate = (bytes: Uint8Array) => {
  const b = zlib.inflateRawSync(bytes)
  return new Uint8Array(b.buffer, b.byteOffset, b.byteLength)
}

describe('vscodeFileUtils, archiveExporter, and removeFromStackCommand', () => {
  const registeredCommands = new Map<string, (...args: any[]) => Promise<void> | void>()
  let textDocuments: MockTextDocument[] = []
  let workspaceRoot = ''
  let tempRoot = ''
  let originalLoad: any
  let readFileCalls: string[] = []
  let statCalls: string[] = []

  let vscodeFileUtils: typeof import('../vscodeFileUtils')
  let archiveExporter: typeof import('../archiveExporter')
  let clipStackModule: typeof import('../clipStack')
  let extensionModule: { activate: (ctx: any) => void; deactivate: () => void } | undefined

  before(async () => {
    tempRoot = await fsp.mkdtemp(path.join(os.tmpdir(), 'clip-relay-file-utils-test-'))
    workspaceRoot = path.join(tempRoot, 'workspace')
    await fsp.mkdir(workspaceRoot, { recursive: true })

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
      StatusBarAlignment: { Left: 1, Right: 2 },
      ProgressLocation: { Notification: 15 },
      Uri: {
        file: (fsPath: string) => makeUri(fsPath),
        joinPath: (base: MockUri, ...segments: string[]) => makeUri(path.join(base.fsPath, ...segments))
      },
      l10n: {
        t: (msg: string, ...args: unknown[]) => msg.replace(/\{(\d+)\}/g, (_m, idx) => String(args[Number(idx)] ?? ''))
      },
      env: {
        clipboard: {
          writeText: async () => {}
        }
      },
      commands: {
        registerCommand: (id: string, cb: (...args: any[]) => Promise<void> | void) => {
          registeredCommands.set(id, cb)
          return { dispose: () => {} }
        },
        executeCommand: async (id: string, ...args: any[]) => {
          const cb = registeredCommands.get(id)
          if (cb) {
            await cb(...args)
          }
        }
      },
      window: {
        activeTextEditor: undefined,
        createStatusBarItem: () => ({
          text: '',
          tooltip: '',
          command: '',
          show: () => {},
          hide: () => {},
          dispose: () => {}
        }),
        withProgress: async (_opts: unknown, task: (progress: any, token: any) => Promise<any>) => {
          const progress = { report: () => {} }
          const token = { isCancellationRequested: false }
          return task(progress, token)
        },
        showInformationMessage: async () => undefined,
        showWarningMessage: async () => undefined,
        showErrorMessage: async () => undefined,
        showQuickPick: async () => undefined
      },
      workspace: {
        get workspaceFolders() {
          return [{ name: path.basename(workspaceRoot), index: 0, uri: makeUri(workspaceRoot) }]
        },
        get textDocuments() {
          return textDocuments
        },
        getWorkspaceFolder,
        asRelativePath: (uri: MockUri) => path.relative(workspaceRoot, uri.fsPath).replace(/\\/g, '/'),
        getConfiguration: () => ({
          get: (_key: string, defaultValue?: unknown) => defaultValue,
          inspect: () => undefined
        }),
        fs: {
          stat: async (uri: MockUri) => {
            statCalls.push(uri.fsPath)
            const st = await fsp.stat(uri.fsPath)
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
          readFile: async (uri: MockUri) => {
            readFileCalls.push(uri.fsPath)
            return new Uint8Array(await fsp.readFile(uri.fsPath))
          }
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

    vscodeFileUtils = require('../vscodeFileUtils')
    archiveExporter = require('../archiveExporter')
    clipStackModule = require('../clipStack')
    extensionModule = require('../extension')
    extensionModule?.activate({ subscriptions: [] })
  })

  beforeEach(() => {
    textDocuments = []
    readFileCalls = []
    statCalls = []
    clipStackModule.ClipStackManager.getInstance().clear()
  })

  after(async () => {
    extensionModule?.deactivate()
    if (originalLoad) {
      ;(Module as any)._load = originalLoad
    }
    if (tempRoot) {
      await fsp.rm(tempRoot, { recursive: true, force: true })
    }
  })

  it('findOpenDocument matches by exact URI string or same-scheme normalized path key', () => {
    const docA: MockTextDocument = {
      uri: makeUri('/proj/src/app.ts', 'file', 'file:///proj/src/app.ts'),
      languageId: 'typescript',
      isDirty: false,
      getText: () => 'const a = 1'
    }
    const docUntitled: MockTextDocument = {
      uri: makeUri('Untitled-1', 'untitled', 'untitled:Untitled-1'),
      languageId: 'plaintext',
      isDirty: true,
      getText: () => 'draft'
    }
    textDocuments = [docA, docUntitled]

    assert.strictEqual(vscodeFileUtils.findOpenDocument(makeUri('/proj/src/app.ts') as any), docA)

    // Different URI string representation (e.g. encoded/alternate) but same scheme + normalized path key
    const altUri = makeUri('\\proj\\src\\app.ts', 'file', 'file:///proj/src/app.ts?alt=1')
    assert.strictEqual(vscodeFileUtils.findOpenDocument(altUri as any), docA)

    // Different scheme with same fsPath must not match
    const wrongSchemeUri = makeUri('/proj/src/app.ts', 'git', 'git:///proj/src/app.ts')
    assert.strictEqual(vscodeFileUtils.findOpenDocument(wrongSchemeUri as any), undefined)

    // Exact match on untitled URI
    assert.strictEqual(
      vscodeFileUtils.findOpenDocument(makeUri('Untitled-1', 'untitled', 'untitled:Untitled-1') as any),
      docUntitled
    )

    assert.strictEqual(vscodeFileUtils.findOpenDocument(makeUri('/proj/src/other.ts') as any), undefined)
  })

  it('isFileHeaderBinary probes first 8KB for file-scheme URIs and returns false for non-file or missing files', async () => {
    const textPath = path.join(workspaceRoot, 'header-text.txt')
    const binPath = path.join(workspaceRoot, 'header-bin.dat')
    await fsp.writeFile(textPath, 'hello world\n'.repeat(1000), 'utf8')
    const binBuf = Buffer.alloc(10_000, 0x41)
    binBuf[100] = 0x00
    await fsp.writeFile(binPath, binBuf)

    assert.strictEqual(await vscodeFileUtils.isFileHeaderBinary(makeUri(textPath) as any), false)
    assert.strictEqual(await vscodeFileUtils.isFileHeaderBinary(makeUri(binPath) as any), true)
    assert.strictEqual(await vscodeFileUtils.isFileHeaderBinary(makeUri(binPath, 'untitled') as any), false)
    assert.strictEqual(
      await vscodeFileUtils.isFileHeaderBinary(makeUri(path.join(workspaceRoot, 'does-not-exist.dat')) as any),
      false
    )
  })

  it('readTextFileWithBudget handles open docs, untitled missing guard, 8KB binary probe, and budget limits', async () => {
    // 1. Open document within budget returns content and languageId without hitting disk
    const openPath = path.join(workspaceRoot, 'open.ts')
    textDocuments = [
      {
        uri: makeUri(openPath),
        languageId: 'typescript',
        isDirty: true,
        getText: () => 'export const x = 1'
      }
    ]
    const openOk = await vscodeFileUtils.readTextFileWithBudget(makeUri(openPath) as any, 100)
    assert.deepStrictEqual(openOk, { status: 'ok', content: 'export const x = 1', languageId: 'typescript' })
    assert.strictEqual(statCalls.length, 0)
    assert.strictEqual(readFileCalls.length, 0)

    // 2. Open document exceeding budget returns too_large
    const openTooLarge = await vscodeFileUtils.readTextFileWithBudget(makeUri(openPath) as any, 5)
    assert.deepStrictEqual(openTooLarge, { status: 'too_large' })

    // 3. Missing untitled document returns missing without calling stat
    textDocuments = []
    const untitledMissing = await vscodeFileUtils.readTextFileWithBudget(
      makeUri('Untitled-9', 'untitled', 'untitled:Untitled-9') as any,
      100
    )
    assert.deepStrictEqual(untitledMissing, { status: 'missing' })
    assert.strictEqual(statCalls.length, 0)

    // 4. Disk file > 8KB with binary header returns binary even when stat.size > remainingBudget, without readFile
    const largeBinPath = path.join(workspaceRoot, 'large.unknown')
    const largeBin = Buffer.alloc(12_000, 0x42)
    largeBin[42] = 0x00
    await fsp.writeFile(largeBinPath, largeBin)

    const largeBinRes = await vscodeFileUtils.readTextFileWithBudget(makeUri(largeBinPath) as any, 100)
    assert.deepStrictEqual(largeBinRes, { status: 'binary' })
    assert.strictEqual(readFileCalls.length, 0)

    // 5. Disk text file exceeding remainingBudget returns too_large without readFile
    const largeTextPath = path.join(workspaceRoot, 'large.txt')
    await fsp.writeFile(largeTextPath, 'a'.repeat(10_000), 'utf8')

    const largeTextRes = await vscodeFileUtils.readTextFileWithBudget(makeUri(largeTextPath) as any, 500)
    assert.deepStrictEqual(largeTextRes, { status: 'too_large' })
    assert.strictEqual(readFileCalls.length, 0)

    // 6. Small disk binary file (<= 8KB) detected via readFile + isBinaryBuffer
    const smallBinPath = path.join(workspaceRoot, 'small.bin')
    await fsp.writeFile(smallBinPath, Buffer.from([0x61, 0x00, 0x62]))
    const smallBinRes = await vscodeFileUtils.readTextFileWithBudget(makeUri(smallBinPath) as any, 500)
    assert.deepStrictEqual(smallBinRes, { status: 'binary' })

    // 7. Disk text file within budget returns ok without languageId
    const diskTextPath = path.join(workspaceRoot, 'disk.txt')
    await fsp.writeFile(diskTextPath, 'hello disk', 'utf8')
    const diskTextRes = await vscodeFileUtils.readTextFileWithBudget(makeUri(diskTextPath) as any, 500)
    assert.deepStrictEqual(diskTextRes, { status: 'ok', content: 'hello disk' })

    // 8. Missing disk file returns missing
    const missingRes = await vscodeFileUtils.readTextFileWithBudget(
      makeUri(path.join(workspaceRoot, 'missing.txt')) as any,
      500
    )
    assert.deepStrictEqual(missingRes, { status: 'missing' })
  })

  it('archiveExporter preserves dirty-document isolation and exact overflow message prefixes', async () => {
    const savedPath = path.join(workspaceRoot, 'saved-bom.txt')
    const dirtyPath = path.join(workspaceRoot, 'dirty.txt')
    // UTF-8 BOM + CRLF on disk
    const rawDiskBytes = Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), Buffer.from('line1\r\nline2\r\n', 'utf8')])
    await fsp.writeFile(savedPath, rawDiskBytes)
    await fsp.writeFile(dirtyPath, 'old disk content', 'utf8')

    textDocuments = [
      {
        uri: makeUri(savedPath),
        languageId: 'plaintext',
        isDirty: false,
        getText: () => 'normalized-without-bom\n'
      },
      {
        uri: makeUri(dirtyPath),
        languageId: 'plaintext',
        isDirty: true,
        getText: () => 'unsaved dirty content'
      }
    ]

    const result = await archiveExporter.exportUrisAsArchiveEnvelope([makeUri(savedPath), makeUri(dirtyPath)] as any, 0)
    assert.ok(result)
    const decoded = await decodeSinglePartArchive(result.envelopeText)
    const entries = await readZipArchive(decoded.zipBytes, { inflateRaw: nodeInflate })
    const byPath = new Map(entries.map((e) => [e.relativePath, e.bytes]))

    // Saved open document must preserve exact disk bytes (BOM + CRLF), not openDoc.getText()
    assert.deepStrictEqual(Buffer.from(byPath.get('saved-bom.txt')!), rawDiskBytes)
    // Dirty open document must use in-memory text
    assert.strictEqual(Buffer.from(byPath.get('dirty.txt')!).toString('utf8'), 'unsaved dirty content')

    // Overflow messages keep exact distinct prefixes for URI export vs clip stack export
    // Use incompressible random bytes so scanBudget (4x maxBytes) passes but final ZIP exceeds maxBytes
    const randomPath = path.join(workspaceRoot, 'incompressible.bin')
    const pseudoRandom = Buffer.alloc(120)
    for (let i = 0; i < pseudoRandom.length; i++) {
      pseudoRandom[i] = (i * 73 + 19) & 0xff
    }
    await fsp.writeFile(randomPath, pseudoRandom)

    await assert.rejects(
      () => archiveExporter.exportUrisAsArchiveEnvelope([makeUri(randomPath)] as any, 50),
      /打包后归档体积 .+ 超过上限 /
    )

    await assert.rejects(
      () =>
        archiveExporter.exportStackItemsAsArchiveEnvelope(
          [
            {
              id: randomPath,
              uri: makeUri(randomPath) as any,
              fsPath: randomPath,
              relativePath: 'incompressible.bin',
              language: 'plaintext',
              isSnippet: false,
              previewText: 'Whole file',
              addedAt: 1
            }
          ],
          50
        ),
      /暂存栈打包后体积 .+ 超过上限 /
    )
  })

  it('removeFromStackCommand removes directories and deleted files via classifyTargetUris', async () => {
    const dirA = path.join(workspaceRoot, 'pkg')
    const dirASibling = path.join(workspaceRoot, 'pkg-v2')
    await fsp.mkdir(dirA, { recursive: true })
    await fsp.mkdir(dirASibling, { recursive: true })

    const fileInDir = path.join(dirA, 'a.ts')
    const fileInSibling = path.join(dirASibling, 'b.ts')
    const deletedFile = path.join(workspaceRoot, 'deleted.ts')
    await fsp.writeFile(fileInDir, 'export const a = 1', 'utf8')
    await fsp.writeFile(fileInSibling, 'export const b = 2', 'utf8')
    await fsp.writeFile(deletedFile, 'export const gone = true', 'utf8')

    const manager = clipStackModule.ClipStackManager.getInstance()
    manager.addItems([
      {
        id: fileInDir,
        uri: makeUri(fileInDir) as any,
        fsPath: fileInDir,
        relativePath: 'pkg/a.ts',
        language: 'typescript',
        isSnippet: false,
        previewText: 'Whole file',
        addedAt: 1
      },
      {
        id: fileInSibling,
        uri: makeUri(fileInSibling) as any,
        fsPath: fileInSibling,
        relativePath: 'pkg-v2/b.ts',
        language: 'typescript',
        isSnippet: false,
        previewText: 'Whole file',
        addedAt: 2
      },
      {
        id: deletedFile,
        uri: makeUri(deletedFile) as any,
        fsPath: deletedFile,
        relativePath: 'deleted.ts',
        language: 'typescript',
        isSnippet: false,
        previewText: 'Whole file',
        addedAt: 3
      }
    ])

    // Remove the file from disk before calling removeFromStackCommand so stat rejects (kind === 'unknown')
    await fsp.rm(deletedFile)

    const removeCmd = registeredCommands.get('copy-code-with-path.removeFromStack')
    assert.ok(removeCmd, 'removeFromStack command must be registered')

    // Removing directory pkg removes pkg/a.ts but keeps pkg-v2/b.ts
    await removeCmd(makeUri(dirA))
    assert.deepStrictEqual(
      manager.getItems().map((i) => i.relativePath),
      ['pkg-v2/b.ts', 'deleted.ts']
    )

    // Removing deleted file still matches via removeByUri
    await removeCmd(makeUri(deletedFile))
    assert.deepStrictEqual(
      manager.getItems().map((i) => i.relativePath),
      ['pkg-v2/b.ts']
    )
  })
})
