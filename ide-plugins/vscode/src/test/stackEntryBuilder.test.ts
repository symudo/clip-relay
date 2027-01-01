import assert from 'node:assert'
import { describe, it } from 'node:test'
import type { StackEntry } from '../clipStackStore'
import { buildMergedStackEntries, formatStackSnippetHeader, toIngestPipeEntries } from '../stackEntryBuilder'

function makeItem(overrides: Partial<StackEntry> & Pick<StackEntry, 'relativePath' | 'isSnippet'>): StackEntry {
  return {
    id: overrides.id ?? `${overrides.relativePath}#${overrides.addedAt ?? 1}`,
    fsPath: overrides.fsPath ?? `/workspace/${overrides.relativePath}`,
    relativePath: overrides.relativePath,
    language: overrides.language ?? 'typescript',
    isSnippet: overrides.isSnippet,
    lineRange: overrides.lineRange,
    snippetContent: overrides.snippetContent,
    previewText: overrides.previewText ?? '',
    addedAt: overrides.addedAt ?? 1
  }
}

describe('stackEntryBuilder', () => {
  it('merges three snippets from the same TypeScript file with language-aware line-range headers', async () => {
    const items: StackEntry[] = [
      makeItem({
        relativePath: 'src/service.ts',
        isSnippet: true,
        language: 'typescript',
        lineRange: 'lines 1-3',
        snippetContent: 'export const a = 1',
        addedAt: 1
      }),
      makeItem({
        relativePath: 'src\\service.ts',
        isSnippet: true,
        language: 'typescript',
        lineRange: 'lines 10-12',
        snippetContent: 'export const b = 2',
        addedAt: 2
      }),
      makeItem({
        relativePath: './src/service.ts',
        isSnippet: true,
        language: 'typescript',
        lineRange: 'lines 20-25',
        snippetContent: 'export const c = 3',
        addedAt: 3
      })
    ]

    const built = await buildMergedStackEntries(items, {
      readWholeFile: async () => null
    })
    assert.ok(built)
    assert.strictEqual(built.length, 1)
    assert.strictEqual(built[0].relativePath, 'src/service.ts')
    assert.strictEqual(built[0].kind, 'text')
    assert.strictEqual(
      built[0].text,
      [
        '// ==================== Snippet (lines 1-3) ====================\nexport const a = 1',
        '// ==================== Snippet (lines 10-12) ====================\nexport const b = 2',
        '// ==================== Snippet (lines 20-25) ====================\nexport const c = 3'
      ].join('\n\n')
    )

    const pipeEntries = toIngestPipeEntries(built)
    assert.strictEqual(pipeEntries.length, 1)
    assert.strictEqual(pipeEntries[0].relativePath, 'src/service.ts')
    assert.strictEqual(pipeEntries[0].contentUtf8, built[0].text)
    assert.strictEqual(pipeEntries[0].contentBase64, undefined)
  })

  it('merges JSON snippets without inserting comment headers', async () => {
    const items: StackEntry[] = [
      makeItem({
        relativePath: 'config.json',
        isSnippet: true,
        language: 'json',
        lineRange: 'lines 1-3',
        snippetContent: '{"a": 1}',
        addedAt: 1
      }),
      makeItem({
        relativePath: 'config.json',
        isSnippet: true,
        language: 'json',
        lineRange: 'lines 5-7',
        snippetContent: '{"b": 2}',
        addedAt: 2
      })
    ]

    const built = await buildMergedStackEntries(items, {
      readWholeFile: async () => null
    })
    assert.ok(built)
    assert.strictEqual(built.length, 1)
    assert.strictEqual(built[0].kind, 'text')
    assert.strictEqual(built[0].text, '{"a": 1}\n\n{"b": 2}')
    assert.ok(!built[0].text.includes('//'))
    assert.ok(!built[0].text.includes('/*'))
  })

  it('formats language-aware comment headers for Python, YAML, and HTML', () => {
    assert.strictEqual(
      formatStackSnippetHeader('scripts/app.py', 'python', 'lines 1-5'),
      '# ==================== Snippet (lines 1-5) ====================\n'
    )
    assert.strictEqual(
      formatStackSnippetHeader('.github/ci.yaml', 'yaml', 'lines 10-20'),
      '# ==================== Snippet (lines 10-20) ====================\n'
    )
    assert.strictEqual(
      formatStackSnippetHeader('web/index.html', 'html', 'lines 2-8'),
      '<!-- ==================== Snippet (lines 2-8) ==================== -->\n'
    )
    assert.strictEqual(formatStackSnippetHeader('package.json', 'json', 'lines 1-4'), '')
    assert.strictEqual(formatStackSnippetHeader('CONFIG.JSON', 'json', 'lines 1-4'), '')
  })

  it('does not misclassify extensionless filenames like json or sql as file extensions', () => {
    assert.strictEqual(
      formatStackSnippetHeader('scripts/json', 'plaintext', 'lines 1-3'),
      '// ==================== Snippet (lines 1-3) ====================\n'
    )
    assert.strictEqual(
      formatStackSnippetHeader('tools/sql', 'plaintext', 'lines 4-6'),
      '// ==================== Snippet (lines 4-6) ====================\n'
    )
    assert.strictEqual(
      formatStackSnippetHeader('Dockerfile', undefined, 'lines 1-2'),
      '# ==================== Snippet (lines 1-2) ====================\n'
    )
    assert.strictEqual(
      formatStackSnippetHeader('Makefile', undefined, 'lines 1-2'),
      '# ==================== Snippet (lines 1-2) ====================\n'
    )
  })

  it('gives whole-file entries precedence over earlier and later snippets for the same normalized path', async () => {
    const rawFileBytes = new Uint8Array([0xef, 0xbb, 0xbf, ...Buffer.from('const full = true;\r\n', 'utf8')])
    const items: StackEntry[] = [
      makeItem({
        relativePath: 'src/app.ts',
        isSnippet: true,
        language: 'typescript',
        lineRange: 'lines 1-2',
        snippetContent: 'const snippetBefore = 1',
        addedAt: 1
      }),
      makeItem({
        relativePath: 'src\\app.ts',
        isSnippet: false,
        language: 'typescript',
        addedAt: 2
      }),
      makeItem({
        relativePath: './src/app.ts',
        isSnippet: true,
        language: 'typescript',
        lineRange: 'lines 10-12',
        snippetContent: 'const snippetAfter = 2',
        addedAt: 3
      })
    ]

    const built = await buildMergedStackEntries(items, {
      readWholeFile: async () => rawFileBytes
    })
    assert.ok(built)
    assert.strictEqual(built.length, 1)
    assert.strictEqual(built[0].relativePath, 'src/app.ts')
    assert.strictEqual(built[0].kind, 'bytes')
    assert.deepStrictEqual(built[0].bytes, rawFileBytes)

    const pipeEntries = toIngestPipeEntries(built)
    assert.strictEqual(pipeEntries.length, 1)
    assert.strictEqual(pipeEntries[0].contentUtf8, undefined)
    assert.strictEqual(pipeEntries[0].contentBase64, Buffer.from(rawFileBytes).toString('base64'))
  })

  it('enforces maxBytes scan budget and supports cancellation', async () => {
    const items: StackEntry[] = [
      makeItem({
        relativePath: 'big.txt',
        isSnippet: true,
        language: 'plaintext',
        snippetContent: 'a'.repeat(100),
        addedAt: 1
      })
    ]

    await assert.rejects(
      () =>
        buildMergedStackEntries(items, {
          maxBytes: 10,
          overflowMessage: 'TOO_BIG',
          readWholeFile: async () => null
        }),
      /TOO_BIG/
    )

    const cancelled = await buildMergedStackEntries(items, {
      isCancelled: () => true,
      readWholeFile: async () => null
    })
    assert.strictEqual(cancelled, null)
  })
})
