import assert from 'node:assert'
import { describe, it } from 'node:test'
import { ClipStackStore } from '../clipStackStore'

describe('ClipStackStore', () => {
  it('deduplicates whole files while allowing multiple snippets from the same file', () => {
    const store = new ClipStackStore()

    store.addItem({
      id: '/proj/a.ts',
      fsPath: '/proj/a.ts',
      relativePath: 'a.ts',
      language: 'typescript',
      isSnippet: false,
      previewText: 'Whole file',
      addedAt: 1
    })
    store.addItem({
      id: '/proj/a.ts',
      fsPath: '/proj/a.ts',
      relativePath: 'a.ts',
      language: 'typescript',
      isSnippet: false,
      previewText: 'Whole file updated',
      addedAt: 2
    })
    assert.strictEqual(store.count(), 1)
    assert.strictEqual(store.getItems()[0].addedAt, 2)

    store.addItem({
      id: '/proj/a.ts#1',
      fsPath: '/proj/a.ts',
      relativePath: 'a.ts',
      language: 'typescript',
      isSnippet: true,
      lineRange: 'lines 1-5',
      snippetContent: 'const x = 1;',
      previewText: 'const x = 1;',
      addedAt: 3
    })
    store.addItem({
      id: '/proj/a.ts#2',
      fsPath: '/proj/a.ts',
      relativePath: 'a.ts',
      language: 'typescript',
      isSnippet: true,
      lineRange: 'lines 20-30',
      snippetContent: 'const y = 2;',
      previewText: 'const y = 2;',
      addedAt: 4
    })
    assert.strictEqual(store.count(), 3)
  })

  it('batch addItems deduplicates whole files in O(N) and reports accurate unique count', () => {
    const store = new ClipStackStore()
    const added = store.addItems([
      {
        id: '1',
        fsPath: '/proj/src/a.ts',
        relativePath: 'src/a.ts',
        language: 'typescript',
        isSnippet: false,
        previewText: 'a-old',
        addedAt: 1
      },
      {
        id: '2',
        fsPath: '/proj/src/a.ts',
        relativePath: 'src/a.ts',
        language: 'typescript',
        isSnippet: false,
        previewText: 'a-new',
        addedAt: 2
      },
      {
        id: '3',
        fsPath: '/proj/src/b.ts',
        relativePath: 'src/b.ts',
        language: 'typescript',
        isSnippet: false,
        previewText: 'b',
        addedAt: 3
      }
    ])

    assert.strictEqual(added, 2)
    assert.strictEqual(store.count(), 2)
    assert.strictEqual(store.getItems()[0].previewText, 'a-new')
  })

  it('supports LIFO pop, removeById, removeByPath, and clear', () => {
    const store = new ClipStackStore()
    store.addItem({
      id: '1',
      fsPath: '/proj/a.ts',
      relativePath: 'a.ts',
      language: 'typescript',
      isSnippet: true,
      lineRange: 'line 1',
      snippetContent: 'a1',
      previewText: 'a1',
      addedAt: 1
    })
    store.addItem({
      id: '2',
      fsPath: '/proj/a.ts',
      relativePath: 'a.ts',
      language: 'typescript',
      isSnippet: true,
      lineRange: 'line 2',
      snippetContent: 'a2',
      previewText: 'a2',
      addedAt: 2
    })
    store.addItem({
      id: '3',
      fsPath: '/proj/b.ts',
      relativePath: 'b.ts',
      language: 'typescript',
      isSnippet: false,
      previewText: 'b',
      addedAt: 3
    })

    const popped = store.popItem()
    assert.strictEqual(popped?.id, '3')
    assert.strictEqual(store.count(), 2)

    assert.strictEqual(store.removeById('1'), true)
    assert.strictEqual(store.removeById('non-existent'), false)
    assert.strictEqual(store.count(), 1)

    assert.strictEqual(store.removeByPath('/proj/a.ts'), 1)
    assert.strictEqual(store.count(), 0)

    store.addItem({
      id: '4',
      fsPath: '/proj/c.ts',
      relativePath: 'c.ts',
      language: 'typescript',
      isSnippet: false,
      previewText: 'c',
      addedAt: 4
    })
    store.clear()
    assert.strictEqual(store.count(), 0)
  })

  it('supports removeByDirectory without matching sibling directories sharing a prefix', () => {
    const store = new ClipStackStore()
    store.addItem({
      id: 'in-dir-file',
      fsPath: '/proj/src/app/a.ts',
      relativePath: 'src/app/a.ts',
      language: 'typescript',
      isSnippet: false,
      previewText: 'a',
      addedAt: 1
    })
    store.addItem({
      id: 'in-dir-snippet',
      fsPath: '/proj/src/app/sub/b.ts',
      relativePath: 'src/app/sub/b.ts',
      language: 'typescript',
      isSnippet: true,
      lineRange: 'line 1',
      snippetContent: 'const b = 1;',
      previewText: 'b',
      addedAt: 2
    })
    store.addItem({
      id: 'sibling-prefix',
      fsPath: '/proj/src/app-v2/c.ts',
      relativePath: 'src/app-v2/c.ts',
      language: 'typescript',
      isSnippet: false,
      previewText: 'c',
      addedAt: 3
    })

    assert.strictEqual(store.removeByDirectory('/proj/src/app'), 2)
    assert.strictEqual(store.count(), 1)
    assert.strictEqual(store.getItems()[0].id, 'sibling-prefix')
  })

  it('skips missing deleted files without emitting fake empty code blocks', async () => {
    const store = new ClipStackStore()
    store.addItem({
      id: 'deleted',
      fsPath: '/proj/deleted.ts',
      relativePath: 'deleted.ts',
      language: 'typescript',
      isSnippet: false,
      previewText: 'Whole file',
      addedAt: 1
    })
    store.addItem({
      id: 'alive',
      fsPath: '/proj/alive.ts',
      relativePath: 'alive.ts',
      language: 'typescript',
      isSnippet: false,
      previewText: 'Whole file',
      addedAt: 2
    })

    const res = await store.formatAll(async (item) => {
      if (item.fsPath.includes('deleted')) {
        return { status: 'missing' }
      }
      return { status: 'ok', content: 'export const ok = true;' }
    })

    assert.strictEqual(res.processedCount, 1)
    assert.strictEqual(res.skippedMissingCount, 1)
    assert.strictEqual(res.stoppedEarly, false)
    assert.ok(!res.content.includes('deleted.ts'))
    assert.ok(res.content.includes('alive.ts'))
  })

  it('handles oversized files via pre-check and never reports false success when first item exceeds limit', async () => {
    const store = new ClipStackStore()
    store.addItem({
      id: 'huge',
      fsPath: '/proj/huge.sql',
      relativePath: 'huge.sql',
      language: 'sql',
      isSnippet: false,
      previewText: 'Whole file',
      addedAt: 1
    })

    const res = await store.formatAll(async () => ({ status: 'too_large' }), 100)
    assert.strictEqual(res.processedCount, 0)
    assert.strictEqual(res.stoppedEarly, true)
    assert.strictEqual(res.content, '')
  })

  it('handles content-detected binary files without emitting NUL bytes', async () => {
    const store = new ClipStackStore()
    store.addItem({
      id: '1',
      fsPath: '/proj/.plugin/cache_data',
      relativePath: '.plugin/cache_data',
      language: 'plaintext',
      isSnippet: false,
      previewText: 'cache_data',
      addedAt: 1
    })
    store.addItem({
      id: '2',
      fsPath: '/proj/src/index.ts',
      relativePath: 'src/index.ts',
      language: 'typescript',
      isSnippet: false,
      previewText: 'index.ts',
      addedAt: 2
    })

    const res = await store.formatAll(async (item) => {
      if (item.fsPath.includes('cache_data')) {
        return { status: 'binary' }
      }
      return { status: 'ok', content: 'export const x = "a\u0000b";' }
    })

    assert.strictEqual(res.processedCount, 2)
    assert.ok(res.content.includes('File: .plugin/cache_data\n'))
    assert.ok(res.content.includes('File: src/index.ts'))
    assert.strictEqual(res.content.includes('\u0000'), false)
  })

  it('formats mixed files and snippets and respects max length limit', async () => {
    const store = new ClipStackStore()
    store.addItem({
      id: '1',
      fsPath: '/proj/a.ts',
      relativePath: 'a.ts',
      language: 'typescript',
      isSnippet: false,
      previewText: 'a',
      addedAt: 1
    })
    store.addItem({
      id: '2',
      fsPath: '/proj/a.ts#s1',
      relativePath: 'a.ts',
      language: 'typescript',
      isSnippet: true,
      lineRange: 'lines 10-12',
      snippetContent: 'return true;',
      previewText: 'return true;',
      addedAt: 2
    })
    store.addItem({
      id: '3',
      fsPath: '/proj/logo.png',
      relativePath: 'logo.png',
      language: 'plaintext',
      isSnippet: false,
      previewText: 'logo',
      addedAt: 3
    })

    const res = await store.formatAll(async () => ({ status: 'ok', content: 'export const a = 1;' }))
    assert.strictEqual(res.processedCount, 3)
    assert.strictEqual(res.stoppedEarly, false)
    assert.ok(res.content.includes('File: a.ts\n\n```typescript\nexport const a = 1;\n```'))
    assert.ok(res.content.includes('File: a.ts (lines 10-12)\n\n```typescript\nreturn true;\n```'))
    assert.ok(res.content.includes('File: logo.png\n'))

    const truncated = await store.formatAll(async () => ({ status: 'ok', content: 'export const a = 1;' }), 60)
    assert.strictEqual(truncated.stoppedEarly, true)
    assert.strictEqual(truncated.processedCount, 1)
  })

  it('reports progress and supports mid-run cancellation in formatAll', async () => {
    const store = new ClipStackStore()
    store.addItem({
      id: '1',
      fsPath: '/proj/a.ts',
      relativePath: 'a.ts',
      language: 'typescript',
      isSnippet: false,
      previewText: 'a',
      addedAt: 1
    })
    store.addItem({
      id: '2',
      fsPath: '/proj/b.ts',
      relativePath: 'b.ts',
      language: 'typescript',
      isSnippet: false,
      previewText: 'b',
      addedAt: 2
    })

    const progressEvents: Array<[number, number, string]> = []
    const okRes = await store.formatAll(async () => ({ status: 'ok', content: 'const x = 1;' }), undefined, {
      onProgress: (processed, total, item) => progressEvents.push([processed, total, item.relativePath])
    })
    assert.strictEqual(okRes.cancelled, false)
    assert.deepStrictEqual(progressEvents, [
      [1, 2, 'a.ts'],
      [2, 2, 'b.ts']
    ])

    let cancelNow = false
    const cancelledRes = await store.formatAll(
      async () => {
        cancelNow = true
        return { status: 'ok', content: 'const x = 1;' }
      },
      undefined,
      { isCancelled: () => cancelNow }
    )
    assert.strictEqual(cancelledRes.cancelled, true)
    assert.strictEqual(cancelledRes.processedCount, 0)
    assert.strictEqual(cancelledRes.content, '')
  })

  it('remains safe when the stack is cleared or mutated during async formatAll', async () => {
    const store = new ClipStackStore()
    store.addItems([
      {
        id: '1',
        fsPath: '/proj/a.ts',
        relativePath: 'a.ts',
        language: 'typescript',
        isSnippet: false,
        previewText: 'a',
        addedAt: 1
      },
      {
        id: '2',
        fsPath: '/proj/b.ts',
        relativePath: 'b.ts',
        language: 'typescript',
        isSnippet: false,
        previewText: 'b',
        addedAt: 2
      }
    ])

    const res = await store.formatAll(async (item) => {
      if (item.id === '1') {
        store.clear()
      }
      return { status: 'ok', content: `// ${item.relativePath}` }
    })

    assert.strictEqual(res.cancelled, false)
    assert.strictEqual(res.processedCount, 2)
    assert.ok(res.content.includes('// a.ts'))
    assert.ok(res.content.includes('// b.ts'))
  })

  it('accounts for block separator length when enforcing maxLength budget', async () => {
    const store = new ClipStackStore()
    store.addItems([
      {
        id: '1',
        fsPath: '/proj/a.ts',
        relativePath: 'a.ts',
        language: 'ts',
        isSnippet: true,
        snippetContent: '1',
        previewText: '1',
        addedAt: 1
      },
      {
        id: '2',
        fsPath: '/proj/b.ts',
        relativePath: 'b.ts',
        language: 'ts',
        isSnippet: true,
        snippetContent: '2',
        previewText: '2',
        addedAt: 2
      }
    ])

    // 单个块: "File: a.ts\n\n```ts\n1\n```\n" 长度 = 24；两块合计 48，加上分隔符 "\n\n---\n\n"(7) 为 55
    const exactTwoWithoutSep = await store.formatAll(async () => ({ status: 'missing' }), 48)
    assert.strictEqual(exactTwoWithoutSep.processedCount, 1)
    assert.strictEqual(exactTwoWithoutSep.stoppedEarly, true)
    assert.ok(exactTwoWithoutSep.content.length <= 48)

    const exactTwoWithSep = await store.formatAll(async () => ({ status: 'missing' }), 55)
    assert.strictEqual(exactTwoWithSep.processedCount, 2)
    assert.strictEqual(exactTwoWithSep.stoppedEarly, false)
    assert.strictEqual(exactTwoWithSep.content.length, 55)
  })

  it('restores a full stack snapshot after clear() or removeById()', () => {
    const store = new ClipStackStore()
    store.addItems([
      {
        id: '1',
        fsPath: '/proj/a.ts',
        relativePath: 'a.ts',
        language: 'ts',
        isSnippet: false,
        previewText: 'a',
        addedAt: 1
      },
      {
        id: '2',
        fsPath: '/proj/b.ts',
        relativePath: 'b.ts',
        language: 'ts',
        isSnippet: true,
        lineRange: 'Lines 1-3',
        snippetContent: 'const b = 2',
        previewText: 'b',
        addedAt: 2
      }
    ])

    const snapshot = store.getItems()
    store.clear()
    assert.strictEqual(store.count(), 0)

    store.restoreSnapshot(snapshot)
    assert.strictEqual(store.count(), 2)
    assert.deepStrictEqual(
      store.getItems().map((i) => i.id),
      ['1', '2']
    )

    const beforeRemove = store.getItems()
    assert.strictEqual(store.removeById('1'), true)
    assert.strictEqual(store.count(), 1)

    store.restoreSnapshot(beforeRemove)
    assert.deepStrictEqual(
      store.getItems().map((i) => i.id),
      ['1', '2']
    )
  })
})
