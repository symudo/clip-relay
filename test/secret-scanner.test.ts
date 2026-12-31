import * as assert from 'node:assert/strict'
import * as fs from 'node:fs'
import * as path from 'node:path'
import { describe, it } from 'node:test'
import * as zlib from 'node:zlib'
import { restoreZipBytesToAttachments } from '../browser-extension/src/shared/archiveRestore'
import { mergeParsedFiles, parseBlockClipText } from '../protocol/ts/blockclipParser'
import {
  MAX_SECRET_SCAN_BYTES,
  redactSecretsInText,
  scanTextForSecrets,
  shannonEntropy
} from '../protocol/ts/secretScanner'
import { buildZipArchive } from '../protocol/ts/zipBuilder'
import { readZipArchive } from '../protocol/ts/zipReader'

const nodeDeflate = (bytes: Uint8Array) => {
  const b = zlib.deflateRawSync(bytes)
  return new Uint8Array(b.buffer, b.byteOffset, b.byteLength)
}

const nodeInflate = (bytes: Uint8Array) => {
  const b = zlib.inflateRawSync(bytes)
  return new Uint8Array(b.buffer, b.byteOffset, b.byteLength)
}

interface SecretVectorCase {
  name: string
  inputParts: string[]
  expectedMatchCount: number
  expectedRules: string[]
  expectedRedacted: string
}

interface SecretVectorFile {
  version: number
  cases: SecretVectorCase[]
}

describe('Cross-Language Content Secret Scanner & Redaction', () => {
  it('passes all shared golden secret fixtures in protocol/vectors/secret-vectors.json', () => {
    const vecPath = path.resolve(process.cwd(), 'protocol/vectors/secret-vectors.json')
    const raw = JSON.parse(fs.readFileSync(vecPath, 'utf8')) as SecretVectorFile
    assert.ok(raw.cases.length >= 15)

    for (const tc of raw.cases) {
      const input = tc.inputParts.join('')
      const scan = scanTextForSecrets(input)
      assert.equal(scan.matchCount, tc.expectedMatchCount, `matchCount mismatch for ${tc.name}`)
      assert.deepEqual(scan.rules, tc.expectedRules, `rules mismatch for ${tc.name}`)

      const redacted = redactSecretsInText(input)
      assert.equal(redacted.redactedText, tc.expectedRedacted, `redactedText mismatch for ${tc.name}`)
      assert.equal(redacted.matchCount, tc.expectedMatchCount, `redacted matchCount mismatch for ${tc.name}`)

      // Redacted output must be clean on rescan
      const rescan = scanTextForSecrets(redacted.redactedText)
      assert.equal(rescan.matchCount, 0, `rescan of redacted output should have 0 matches for ${tc.name}`)
    }
  })

  it('flags source files containing secrets in BlockClip parsing and ZIP extraction', async () => {
    const awsKey = ['AKIA', '9X8Y7Z6W5V4U3T2S'].join('')
    const ghToken = ['ghp_', '9kLmN2pQ5rS8tV1wX4yZ0aB3cD6eF9gH2jK4'].join('')
    const configCode = `export const config = {\n  aws: "${awsKey}",\n  github: "${ghToken}"\n}\n`
    const cleanCode = 'export const appName = "ClipRelay"\n'

    // BlockClip parsing
    const bcText = [
      'File: src/config.ts',
      '```ts',
      configCode.trimEnd(),
      '```',
      '',
      'File: src/app.ts',
      '```ts',
      cleanCode.trimEnd(),
      '```'
    ].join('\n')

    const merged = mergeParsedFiles(parseBlockClipText(bcText))
    const byPath = new Map(merged.map((m) => [m.relativePath, m]))
    assert.equal(byPath.get('src/config.ts')?.isSensitive, true)
    assert.equal(byPath.get('src/config.ts')?.secretMatchCount, 2)
    assert.deepEqual(byPath.get('src/config.ts')?.secretRules, ['AWS_ACCESS_KEY', 'GITHUB_TOKEN'])
    assert.equal(byPath.get('src/app.ts')?.isSensitive, false)
    assert.equal(byPath.get('src/app.ts')?.secretMatchCount, 0)

    // ZIP extraction
    const zip = await buildZipArchive(
      [
        { relativePath: 'proj/src/config.ts', content: configCode },
        { relativePath: 'proj/src/app.ts', content: cleanCode }
      ],
      { deflateRaw: nodeDeflate }
    )
    const extracted = await readZipArchive(zip.bytes, { inflateRaw: nodeInflate })
    const zipByPath = new Map(extracted.map((e) => [e.relativePath, e]))
    assert.equal(zipByPath.get('proj/src/config.ts')?.isSensitive, true)
    assert.equal(zipByPath.get('proj/src/config.ts')?.secretMatchCount, 2)
    assert.deepEqual(zipByPath.get('proj/src/config.ts')?.secretRules, ['AWS_ACCESS_KEY', 'GITHUB_TOKEN'])
    assert.equal(zipByPath.get('proj/src/app.ts')?.isSensitive, false)

    // Quick-inject through restoreZipBytesToAttachments with excludeSensitive=true must strip proj/src/config.ts
    const restored = await restoreZipBytesToAttachments(zip.bytes, 'proj.zip', 'zip', true, '', {
      zipReadOptions: { inflateRaw: nodeInflate },
      zipBuildOptions: { deflateRaw: nodeDeflate }
    })
    assert.equal(restored.attachments.length, 1)
    const deliveredEntries = await readZipArchive(restored.attachments[0].bytes, { inflateRaw: nodeInflate })
    assert.deepEqual(
      deliveredEntries.map((e) => e.relativePath),
      ['proj/src/app.ts']
    )
  })

  it('skips files exceeding MAX_SECRET_SCAN_BYTES and scans 50-file bundle in under 50 ms', () => {
    const oversized = `${'a'.repeat(MAX_SECRET_SCAN_BYTES + 10)}${['AKIA', '9X8Y7Z6W5V4U3T2S'].join('')}`
    assert.equal(scanTextForSecrets(oversized).matchCount, 0)
    assert.ok(shannonEntropy('aB3$kL9mN2pQ5rS8tV1wX4yZ') >= 3.5)

    const sampleFile = Array.from(
      { length: 80 },
      (_, i) => `export function helper${i}(input: string): string { return input.trim() + "_${i}" }`
    ).join('\n')
    const bundle = Array.from({ length: 50 }, () => sampleFile)

    const start = performance.now()
    let totalMatches = 0
    for (const content of bundle) {
      totalMatches += scanTextForSecrets(content).matchCount
    }
    const elapsedMs = performance.now() - start
    assert.equal(totalMatches, 0)
    assert.ok(elapsedMs < 50, `Expected 50-file scan < 50ms, took ${elapsedMs.toFixed(2)}ms`)
  })

  it('enforces MAX_SECRET_SCAN_BYTES by UTF-8 byte length (matching Rust) and scans unclosed PEM headers linearly', () => {
    // 200,000 CJK chars = 200,000 UTF-16 code units (< 512 KiB) but 600,000 UTF-8 bytes (> 512 KiB)
    const cjkOverUtf8Cap = `${['AKIA', '9X8Y7Z6W5V4U3T2S'].join('')}\n${'中'.repeat(200_000)}`
    assert.ok(cjkOverUtf8Cap.length < MAX_SECRET_SCAN_BYTES)
    assert.ok(Buffer.byteLength(cjkOverUtf8Cap, 'utf8') > MAX_SECRET_SCAN_BYTES)
    assert.equal(scanTextForSecrets(cjkOverUtf8Cap).matchCount, 0)

    // 2,000 repeated unclosed PEM BEGIN markers must not backtrack quadratically
    const pathological = '-----BEGIN RSA PRIVATE KEY-----\n'.repeat(2_000)
    const start = performance.now()
    const pemRes = scanTextForSecrets(pathological)
    const elapsedMs = performance.now() - start
    assert.equal(pemRes.matchCount, 0)
    assert.ok(elapsedMs < 50, `Expected linear PEM scan < 50ms, took ${elapsedMs.toFixed(2)}ms`)
  })

  it('restoreZipBytesToAttachments preserves zero-decompression fast path for preScanned and clean archives', async () => {
    const cleanZip = await buildZipArchive(
      [
        { relativePath: 'src/index.ts', content: 'export const ok = true;\n' },
        { relativePath: 'assets/photo.png', content: new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) }
      ],
      { deflateRaw: nodeDeflate }
    )

    // 1. Clean archive with excludeSensitive=true must reuse the exact original zipBytes reference (fast path)
    const cleanRestored = await restoreZipBytesToAttachments(cleanZip.bytes, 'clean.zip', 'zip', true, '', {
      zipReadOptions: { inflateRaw: nodeInflate },
      zipBuildOptions: { deflateRaw: nodeDeflate }
    })
    assert.equal(cleanRestored.attachments.length, 1)
    assert.strictEqual(
      cleanRestored.attachments[0].bytes,
      cleanZip.bytes,
      'clean archive should stay on the zero-decompression fast path'
    )

    // 2. Native-host preScanned=true archive must stay on the fast path without even invoking inflateRaw
    const preScannedRestored = await restoreZipBytesToAttachments(cleanZip.bytes, 'clean.zip', 'zip', true, '', {
      preScanned: true,
      zipReadOptions: {
        inflateRaw: () => {
          throw new Error('inflateRaw must not be called when preScanned=true')
        }
      },
      zipBuildOptions: { deflateRaw: nodeDeflate }
    })
    assert.strictEqual(preScannedRestored.attachments[0].bytes, cleanZip.bytes)
  })
})
