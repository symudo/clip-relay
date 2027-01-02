import * as assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import { boot } from '../browser-extension/src/sidepanel/main'
import { createPlainTextWorkbenchItem } from '../browser-extension/src/sidepanel/plainTextController'
import { DEMO_ITEMS, type WorkbenchItem, WorkbenchStore } from '../browser-extension/src/sidepanel/workbenchStore'

function makeItem(overrides: Partial<WorkbenchItem> & { id: string; relativePath: string }): WorkbenchItem {
  const textContent = overrides.textContent ?? 'export const ok = true\n'
  const bytes = overrides.bytes ?? new TextEncoder().encode(textContent)
  return {
    bytes,
    isBinary: false,
    isMedia: false,
    isSensitive: false,
    mimeType: 'text/plain',
    language: 'typescript',
    textContent,
    snippetCount: 1,
    estimatedTokens: 6,
    ...overrides
  }
}

describe('Sidepanel main.ts Node import safety', () => {
  it('exports boot() without executing browser side effects when imported in Node', () => {
    assert.equal(typeof boot, 'function')
  })
})

describe('WorkbenchStore', () => {
  it('merges items, normalizes paths, deduplicates replacements, and skips empty paths', () => {
    const store = new WorkbenchStore()

    const first = store.mergeIntoWorkbench(
      [
        makeItem({ id: 'a1', relativePath: './src\\app\\index.ts', textContent: 'const v = 1\n' }),
        makeItem({ id: 'empty', relativePath: '   ' })
      ],
      { excludeSensitiveByDefault: true }
    )
    assert.deepEqual(first, { added: 1, touched: 1 })
    assert.equal(store.getItems().length, 1)
    assert.equal(store.getItems()[0].relativePath, 'src/app/index.ts')

    // Uncheck old item, then replace same normalized path -> replacement resets unchecked state for non-sensitive file
    store.setChecked('a1', false)
    assert.equal(store.getChosenItems().length, 0)

    const second = store.mergeIntoWorkbench(
      [makeItem({ id: 'a2', relativePath: 'src/app/index.ts', textContent: 'const v = 2\n' })],
      { excludeSensitiveByDefault: true }
    )
    assert.deepEqual(second, { added: 0, touched: 1 })
    assert.equal(store.getItems().length, 1)
    assert.equal(store.getItems()[0].id, 'a2')
    assert.equal(store.isChecked('a2'), true)
    assert.equal(store.getUncheckedIds().has('a1'), false)
  })

  it('auto-excludes sensitive paths and secret-bearing text when excludeSensitiveByDefault is true', () => {
    const secretToken = ['AKIA', '9X8Y7Z6W5V4U3T2S'].join('')
    const store = new WorkbenchStore()

    store.mergeIntoWorkbench(
      [
        makeItem({ id: 's1', relativePath: '.env.local', textContent: 'NODE_ENV=dev\n' }),
        makeItem({ id: 's2', relativePath: 'src/config.ts', textContent: `export const KEY = "${secretToken}"\n` }),
        makeItem({ id: 's3', relativePath: 'src/safe.ts', textContent: 'export const ok = 1\n' })
      ],
      { excludeSensitiveByDefault: true }
    )

    const byId = new Map(store.getItems().map((item) => [item.id, item]))
    assert.equal(byId.get('s1')?.isSensitive, true)
    assert.equal(byId.get('s2')?.isSensitive, true)
    assert.ok((byId.get('s2')?.secretMatchCount ?? 0) > 0)
    assert.equal(byId.get('s3')?.isSensitive, false)

    assert.equal(store.isChecked('s1'), false)
    assert.equal(store.isChecked('s2'), false)
    assert.equal(store.isChecked('s3'), true)
    assert.deepEqual(
      store.getChosenItems().map((i) => i.id),
      ['s3']
    )

    // With excludeSensitiveByDefault: false, sensitive files remain checked
    const permissive = new WorkbenchStore()
    permissive.mergeIntoWorkbench(DEMO_ITEMS, { excludeSensitiveByDefault: false })
    assert.equal(permissive.getChosenItems().length, DEMO_ITEMS.length)
  })

  it('redacts secrets in text items and restores exact original state on undo', () => {
    const secretToken = ['ghp_', '9kLmN2pQ5rS8tV1wX4yZ0aB3cD6eF9gH2jK4'].join('')
    const store = new WorkbenchStore()
    store.setLastArchiveSource({ bytes: new Uint8Array([1, 2, 3]), name: 'orig.zip', initialCount: 2 })

    store.mergeIntoWorkbench(
      [
        makeItem({ id: 'code', relativePath: 'src/auth.ts', textContent: `const token = "${secretToken}"\n` }),
        makeItem({ id: 'env', relativePath: '.env', textContent: `GITHUB_TOKEN=${secretToken}\n` }),
        makeItem({
          id: 'bin',
          relativePath: 'assets/logo.png',
          isBinary: true,
          isMedia: true,
          textContent: undefined,
          bytes: new Uint8Array([0x89, 0x50, 0x4e, 0x47])
        })
      ],
      { excludeSensitiveByDefault: true }
    )

    assert.equal(store.isChecked('code'), false)
    assert.equal(store.isChecked('env'), false)

    const redactResult = store.redactSecrets()
    assert.equal(redactResult.redactedFiles, 2)
    assert.ok(redactResult.totalRedacted >= 2)
    assert.equal(store.getLastArchiveSource(), null)

    const codeAfter = store.getItems().find((i) => i.id === 'code')!
    const envAfter = store.getItems().find((i) => i.id === 'env')!
    assert.equal(codeAfter.textContent?.includes(secretToken), false)
    assert.equal(codeAfter.secretMatchCount, 0)
    assert.equal(codeAfter.isSensitive, false)
    assert.equal(store.isChecked('code'), true, 'non-sensitive path with redacted secret should be re-checked')
    assert.ok(codeAfter.originalBeforeRedaction)

    // .env remains sensitive by path even after secret redaction, so it stays unchecked
    assert.equal(envAfter.textContent?.includes(secretToken), false)
    assert.equal(envAfter.secretMatchCount, 0)
    assert.equal(envAfter.isSensitive, true)
    assert.equal(store.isChecked('env'), false)

    const undoResult = store.undoRedactSecrets()
    assert.equal(undoResult.restoredFiles, 2)

    const codeRestored = store.getItems().find((i) => i.id === 'code')!
    const envRestored = store.getItems().find((i) => i.id === 'env')!
    assert.equal(codeRestored.textContent, `const token = "${secretToken}"\n`)
    assert.ok((codeRestored.secretMatchCount ?? 0) > 0)
    assert.equal(codeRestored.isSensitive, true)
    assert.equal(codeRestored.originalBeforeRedaction, undefined)
    assert.equal(store.isChecked('code'), false, 'undo restores prior unchecked state')
    assert.equal(envRestored.textContent, `GITHUB_TOKEN=${secretToken}\n`)
    assert.equal(store.isChecked('env'), false)
  })

  it('supports createPlainTextWorkbenchItem, selection toggles, removeItem, and snapshot restore', () => {
    const store = new WorkbenchStore()
    const plain = createPlainTextWorkbenchItem({
      id: store.nextId('raw'),
      rawText: 'console.log("hello")\n',
      customName: 'snippet',
      defaultExt: 'ts',
      smartFileName: false
    })
    assert.equal(plain.relativePath, 'snippet.ts')
    assert.equal(plain.isBinary, false)
    assert.equal(plain.isSensitive, false)

    store.mergeIntoWorkbench([plain, makeItem({ id: 'env', relativePath: '.env.production' })], {
      excludeSensitiveByDefault: false
    })
    assert.equal(store.getChosenItems().length, 2)

    store.excludeSensitive()
    assert.deepEqual(
      store.getChosenItems().map((i) => i.id),
      [plain.id]
    )

    store.invertSelection()
    assert.deepEqual(
      store.getChosenItems().map((i) => i.id),
      ['env']
    )

    store.selectAll()
    assert.equal(store.getChosenItems().length, 2)

    const savedItems = [...store.getItems()]
    const savedUnchecked = new Set(['env'])
    store.clear()
    assert.equal(store.getItems().length, 0)

    store.restoreSnapshot({ items: savedItems, uncheckedIds: savedUnchecked, lastArchiveSource: null })
    assert.equal(store.getItems().length, 2)
    assert.equal(store.isChecked('env'), false)

    const removedIdx = store.removeItem('env')
    assert.equal(removedIdx, 1)
    assert.equal(store.getItems().length, 1)
  })
})
