import * as assert from 'node:assert/strict'
import * as fs from 'node:fs'
import * as path from 'node:path'
import { describe, it } from 'node:test'
import * as zlib from 'node:zlib'
import {
  ArchiveReassemblyStore,
  MemoryReassemblyBackend
} from '../browser-extension/src/background/archiveReassemblyStore'
import { resolveSiteAdapter } from '../browser-extension/src/content/adapters/registry'
import { buildChannelOrder } from '../browser-extension/src/content/delivery'
import { buildRestoreAttachments, splitPlainTextAttachment } from '../browser-extension/src/shared/archiveRestore'
import {
  loadSettings,
  loadSiteStrategies,
  sanitizeSettings,
  saveSettings,
  saveSiteStrategy
} from '../browser-extension/src/shared/settings'
import {
  ArchivePartReassembler,
  decodeSinglePartArchive,
  encodeArchiveParts,
  MAX_PENDING_TRANSFERS,
  PENDING_TRANSFER_TTL_MS,
  probeArchiveEnvelope,
  sha256HexSync
} from '../protocol/ts/archiveEnvelope'
import { parseBlockClipText } from '../protocol/ts/blockclipParser'
import { inferArchiveFileName } from '../protocol/ts/fileNaming'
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

describe('CR-ARCHIVE-V1 Protocol & Dual-Mode Restoration', () => {
  it('roundtrips mixed folder hierarchy (code + PNG + PDF + sensitive .env) losslessly through ZIP & CR-ARCHIVE-V1', async () => {
    const codeBytes = new TextEncoder().encode('export const hello = "world"\n')
    const pngBytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4, 5, 6, 7, 8])
    const pdfBytes = new TextEncoder().encode('%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n')
    const envBytes = new TextEncoder().encode('SECRET_KEY=top-secret\n')

    const zip = await buildZipArchive(
      [
        { relativePath: 'my-app/src/index.ts', content: codeBytes },
        { relativePath: 'my-app/assets/screen.png', content: pngBytes },
        { relativePath: 'my-app/docs/spec.pdf', content: pdfBytes },
        { relativePath: 'my-app/.env.local', content: envBytes }
      ],
      { deflateRaw: nodeDeflate }
    )

    const { parts } = await encodeArchiveParts(zip.bytes, {
      name: 'my-app.zip',
      files: 4,
      mediaCount: 2
    })
    assert.equal(parts.length, 1)

    const probe = probeArchiveEnvelope(parts[0])
    assert.equal(probe.match, true)
    assert.equal(probe.header?.name, 'my-app.zip')
    assert.equal(probe.header?.files, 4)
    assert.equal(probe.header?.mediaCount, 2)

    const { zipBytes } = await decodeSinglePartArchive(parts[0])
    assert.deepEqual(zipBytes, zip.bytes)

    const extracted = await readZipArchive(zipBytes, { inflateRaw: nodeInflate })
    assert.equal(extracted.length, 4)

    const byPath = new Map(extracted.map((e) => [e.relativePath, e]))
    assert.equal(byPath.get('my-app/src/index.ts')?.isBinary, false)
    assert.equal(byPath.get('my-app/src/index.ts')?.textContent, 'export const hello = "world"\n')
    assert.equal(byPath.get('my-app/assets/screen.png')?.isBinary, true)
    assert.equal(byPath.get('my-app/assets/screen.png')?.mimeType, 'image/png')
    assert.deepEqual(byPath.get('my-app/assets/screen.png')?.bytes, pngBytes)
    assert.equal(byPath.get('my-app/docs/spec.pdf')?.mimeType, 'application/pdf')
    assert.deepEqual(byPath.get('my-app/docs/spec.pdf')?.bytes, pdfBytes)
    assert.equal(byPath.get('my-app/.env.local')?.isSensitive, true)

    // Mode 1: Full ZIP tree (excluding sensitive)
    const nonSensitive = extracted.filter((e) => !e.isSensitive)
    const zipRestore = await buildRestoreAttachments(nonSensitive, 'zip')
    assert.equal(zipRestore.attachments.length, 1)
    assert.equal(zipRestore.attachments[0].mimeType, 'application/zip')

    // Mode 2: Hybrid Markdown + standalone PNG & PDF attachments
    const hybridRestore = await buildRestoreAttachments(nonSensitive, 'hybrid_md')
    assert.equal(hybridRestore.attachments.length, 3)
    assert.equal(hybridRestore.attachments[0].mimeType, 'text/markdown')
    const mdText = new TextDecoder().decode(hybridRestore.attachments[0].bytes)
    assert.ok(mdText.includes('my-app/src/index.ts'))
    assert.ok(mdText.includes('Companion Media & Binary Attachments'))
    assert.ok(mdText.includes('my-app/assets/screen.png'))
    assert.equal(hybridRestore.attachments[1].fileName, 'screen.png')
    assert.equal(hybridRestore.attachments[1].mimeType, 'image/png')
    assert.deepEqual(hybridRestore.attachments[1].bytes, pngBytes)
    assert.equal(hybridRestore.attachments[2].fileName, 'spec.pdf')
    assert.equal(hybridRestore.attachments[2].mimeType, 'application/pdf')
  })

  it('splits large archives into multiple parts, reassembles out-of-order, and rejects tampered data', async () => {
    // 180 KB incompressible pseudo-random bytes -> 3 parts at 64 KB chunk size
    const raw = new Uint8Array(180 * 1024)
    let state = 0x12345678
    for (let i = 0; i < raw.length; i++) {
      state = (Math.imul(state, 1664525) + 1013904223) >>> 0
      raw[i] = state >>> 24
    }

    const { parts } = await encodeArchiveParts(raw, {
      name: 'large.zip',
      partRawBytes: 64 * 1024
    })
    assert.equal(parts.length, 3)

    const reassembler = new ArchivePartReassembler()
    const p3 = await reassembler.pushText(parts[2])
    assert.equal(p3.complete, false)
    assert.deepEqual(p3.receivedParts, [3])

    const p1 = await reassembler.pushText(parts[0])
    assert.equal(p1.complete, false)
    assert.deepEqual(p1.receivedParts, [1, 3])

    const p2 = await reassembler.pushText(parts[1])
    assert.equal(p2.complete, true)
    assert.ok(p2.zipBytes)
    assert.equal(sha256HexSync(p2.zipBytes), sha256HexSync(raw))

    // Tampered payload byte on final part must trigger SHA-256 mismatch rejection
    const lines = parts[2].split('\n')
    const flipChar = lines[2][0] === 'A' ? 'B' : 'A'
    const tamperedPart3 = [lines[0], lines[1], `${flipChar}${lines[2].slice(1)}`, lines[3]].join('\n')
    const badReassembler = new ArchivePartReassembler()
    await badReassembler.pushText(parts[0])
    await badReassembler.pushText(parts[1])
    await assert.rejects(() => badReassembler.pushText(tamperedPart3), /SHA-256 mismatch/)
  })

  it('decodes cross-language golden CR-ARCHIVE-V1 vector produced by Rust relay-app byte-for-byte', async () => {
    const vectorPath = path.resolve(process.cwd(), 'protocol/vectors/golden-archive.txt')
    assert.ok(fs.existsSync(vectorPath), `Missing golden vector at ${vectorPath}`)
    const rawEnvelope = fs.readFileSync(vectorPath, 'utf8')
    const { header, zipBytes } = await decodeSinglePartArchive(rawEnvelope)
    assert.equal(header.name, 'golden_project.zip')
    assert.equal(header.files, 4)
    assert.equal(header.mediaCount, 2)

    const extracted = await readZipArchive(zipBytes, { inflateRaw: nodeInflate })
    const byPath = new Map(extracted.map((e) => [e.relativePath, e]))
    assert.equal(byPath.get('src/hello.ts')?.textContent, 'export const msg = "你好 ClipRelay"\n')
    assert.equal(byPath.get('中文目录/说明.md')?.textContent, '# 全媒体中转测试\n')
    assert.equal(byPath.get('assets/dot.png')?.mimeType, 'image/png')
    assert.equal(byPath.get('assets/dot.png')?.bytes[0], 0x89)
    assert.equal(byPath.get('docs/guide.pdf')?.mimeType, 'application/pdf')
    assert.ok(new TextDecoder().decode(byPath.get('docs/guide.pdf')?.bytes).startsWith('%PDF-1.7'))
  })
})

describe('Browser Extension Adapters, Manifests & Settings', () => {
  it('routes AI sites accurately and configures WorkBuddy for paste-first inline file tags', () => {
    assert.equal(resolveSiteAdapter('gemini.google.com').id, 'gemini')
    assert.equal(resolveSiteAdapter('aistudio.google.com').id, 'aistudio')
    assert.equal(resolveSiteAdapter('chatgpt.com').id, 'chatgpt')
    assert.equal(resolveSiteAdapter('www.workbuddy.com').id, 'generic')

    for (const host of ['www.workbuddy.cn', 'www.workbuddy.ai']) {
      const wb = resolveSiteAdapter(host)
      assert.equal(wb.defaultOrder[0], 'paste')
      assert.equal(wb.allowAttachmentSignalsInsideEditor, true)
      assert.ok(wb.attachmentPreviewSelectors.some((s) => s.includes('fileTag')))
    }

    assert.deepEqual(buildChannelOrder('auto', ['paste', 'input', 'drop'], 'input'), ['input', 'paste', 'drop'])
  })

  it('validates Chrome & Firefox manifests have clipboardRead/Write and NO nativeMessaging', () => {
    const chrome = JSON.parse(
      fs.readFileSync(path.resolve(process.cwd(), 'browser-extension/manifests/manifest.chrome.json'), 'utf8')
    )
    const firefox = JSON.parse(
      fs.readFileSync(path.resolve(process.cwd(), 'browser-extension/manifests/manifest.firefox.json'), 'utf8')
    )
    for (const m of [chrome, firefox]) {
      assert.equal(m.manifest_version, 3)
      assert.ok(m.permissions.includes('clipboardRead'))
      assert.ok(m.permissions.includes('clipboardWrite'))
      assert.ok(!m.permissions.includes('nativeMessaging'))
      assert.ok(Array.isArray(m.host_permissions) && m.host_permissions.includes('https://*/*'))
      assert.ok(m.host_permissions.includes('http://*/*'))
      const matches: string[] = m.content_scripts[0].matches
      assert.ok(matches.includes('*://gemini.google.com/*'))
      assert.ok(matches.includes('*://chatgpt.com/*'))
      assert.ok(matches.includes('*://*.workbuddy.cn/*'))
      assert.ok(matches.includes('*://*.workbuddy.ai/*'))
    }
    assert.equal(firefox.browser_specific_settings?.gecko?.id, 'clip-relay@symudo.github.io')
  })

  it('sanitizes settings with zip and hybrid_md restore modes', () => {
    const clean = sanitizeSettings({
      restoreMode: 'hybrid_md',
      uploadMode: 'paste',
      longTextThreshold: 9999999,
      defaultTextExt: '.exe'
    })
    assert.equal(clean.restoreMode, 'hybrid_md')
    assert.equal(clean.uploadMode, 'paste')
    assert.equal(clean.longTextThreshold, 200_000)
    assert.equal(clean.defaultTextExt, '.txt')
  })

  it('annotates renamed companion media filenames in hybrid_md markdown summary', async () => {
    const pngA = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 1, 2, 3])
    const pngB = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 4, 5, 6])
    const restored = await buildRestoreAttachments(
      [
        {
          relativePath: 'app/src/main.ts',
          bytes: new TextEncoder().encode('export const x = 1\n'),
          isBinary: false,
          isMedia: false,
          isSensitive: false,
          mimeType: 'text/plain',
          language: 'ts',
          textContent: 'export const x = 1\n'
        },
        {
          relativePath: 'app/a/logo.png',
          bytes: pngA,
          isBinary: true,
          isMedia: true,
          isSensitive: false,
          mimeType: 'image/png',
          language: 'plaintext'
        },
        {
          relativePath: 'app/b/logo.png',
          bytes: pngB,
          isBinary: true,
          isMedia: true,
          isSensitive: false,
          mimeType: 'image/png',
          language: 'plaintext'
        }
      ],
      'hybrid_md'
    )

    assert.equal(restored.attachments.length, 3)
    const mdText = new TextDecoder().decode(restored.attachments[0].bytes)
    assert.ok(mdText.includes('`app/a/logo.png` → 附件 `logo.png`'))
    assert.ok(mdText.includes('`app/b/logo.png` → 附件 `app__b__logo.png`'))
    assert.equal(restored.attachments[1].fileName, 'logo.png')
    assert.equal(restored.attachments[2].fileName, 'app__b__logo.png')
  })

  it('persists and reloads browser extension settings via chrome.storage.local callback API', async () => {
    const store: Record<string, unknown> = {}
    const prevChrome = (globalThis as any).chrome
    ;(globalThis as any).chrome = {
      runtime: {},
      storage: {
        local: {
          get(key: string, cb: (items: Record<string, unknown>) => void) {
            cb({ [key]: store[key] })
          },
          set(obj: Record<string, unknown>, cb: () => void) {
            Object.assign(store, obj)
            cb()
          }
        }
      }
    }
    try {
      await saveSettings({
        restoreMode: 'hybrid_md',
        themeMode: 'dark',
        uploadMode: 'paste',
        longTextThreshold: 9500,
        autoInterceptLongText: false,
        excludeSensitiveByDefault: false
      })
      // Switching back to zip while content script writes per-site channel strategy must NEVER clobber restoreMode
      await Promise.all([saveSettings({ restoreMode: 'zip' }), saveSiteStrategy('workbuddy-cn', 'paste')])
      const reloaded = await loadSettings()
      const strategies = await loadSiteStrategies()
      assert.equal(reloaded.restoreMode, 'zip')
      assert.equal(reloaded.themeMode, 'dark')
      assert.equal(reloaded.uploadMode, 'paste')
      assert.equal(reloaded.longTextThreshold, 9500)
      assert.equal(reloaded.autoInterceptLongText, false)
      assert.equal(reloaded.excludeSensitiveByDefault, false)
      assert.equal(strategies['workbuddy-cn'], 'paste')
    } finally {
      ;(globalThis as any).chrome = prevChrome
    }
  })

  it('decodes GB18030 text losslessly, keeps SVG as companion media, and reuses prebuilt ZIP with customName', async () => {
    // GBK bytes for "中文测试": 0xD6 0xD0 0xCE 0xC4 0xB2 0xE2 0xCA 0xD4
    const gbkBytes = new Uint8Array([0xd6, 0xd0, 0xce, 0xc4, 0xb2, 0xe2, 0xca, 0xd4])
    const svgBytes = new TextEncoder().encode('<svg xmlns="http://www.w3.org/2000/svg"></svg>')
    const built = await buildZipArchive(
      [
        { relativePath: 'legacy/readme.txt', content: gbkBytes },
        { relativePath: 'assets/icon.svg', content: svgBytes }
      ],
      { deflateRaw: nodeDeflate }
    )
    const extracted = await readZipArchive(built.bytes, { inflateRaw: nodeInflate })
    const txtEntry = extracted.find((e) => e.relativePath === 'legacy/readme.txt')
    assert.ok(txtEntry)
    assert.equal(txtEntry.isBinary, false)
    assert.equal(txtEntry.textContent, '中文测试')

    // zip mode with customName must reuse exact prebuilt bytes & sanitize filename
    const zipRestored = await buildRestoreAttachments(extracted, 'zip', 'my:custom/pack.md', built.bytes, 'orig.zip')
    assert.equal(zipRestored.attachments.length, 1)
    assert.equal(zipRestored.attachments[0].bytes, built.bytes)
    assert.equal(zipRestored.attachments[0].fileName, 'my_custom_pack.zip')

    // hybrid_md mode must consistently split SVG as companion media attachment
    const hybrid = await buildRestoreAttachments(extracted, 'hybrid_md', 'bundle.zip')
    assert.equal(hybrid.attachments.length, 2)
    assert.equal(hybrid.attachments[0].fileName, 'bundle.md')
    assert.equal(hybrid.attachments[1].fileName, 'icon.svg')
    assert.equal(inferArchiveFileName(['a.ts'], '.md', 'foo.zip').fileName, 'foo.md')
  })

  it('cancels dangling File: header on ordinary prose and returns most-recent pending reassembly', async () => {
    const proseLog = [
      'Error in File: config.yaml',
      'File: config.yaml',
      'Some ordinary log explanation line that is not a code block',
      '```json',
      '{"ok":true}',
      '```'
    ].join('\n')
    assert.equal(parseBlockClipText(proseLog).length, 0)

    const makeNoise = (seed: number, len: number) => {
      const out = new Uint8Array(len)
      let x = seed >>> 0
      for (let i = 0; i < len; i++) {
        x = (Math.imul(x, 1664525) + 1013904223) >>> 0
        out[i] = (x >>> 24) & 0xff
      }
      return out
    }
    const zipA = await buildZipArchive([{ relativePath: 'a.bin', content: makeNoise(1, 140_000) }], {
      deflateRaw: nodeDeflate
    })
    const zipB = await buildZipArchive([{ relativePath: 'b.bin', content: makeNoise(2, 140_000) }], {
      deflateRaw: nodeDeflate
    })
    const partsA = await encodeArchiveParts(zipA.bytes, { name: 'alpha.zip', partRawBytes: 64 * 1024 })
    const partsB = await encodeArchiveParts(zipB.bytes, { name: 'beta.zip', partRawBytes: 64 * 1024 })
    assert.ok(partsA.parts.length >= 2 && partsB.parts.length >= 2)
    const ra = new ArchivePartReassembler()
    await ra.pushText(partsA.parts[0])
    await new Promise((r) => setTimeout(r, 10))
    await ra.pushText(partsB.parts[0])
    const latest = ra.getPending()
    assert.equal(latest?.name, 'beta.zip')

    // partRawBytes === 0 must emit a single unsplit part regardless of archive size
    const unsplit = await encodeArchiveParts(zipA.bytes, { name: 'unsplit.zip', partRawBytes: 0 })
    assert.equal(unsplit.parts.length, 1)
    const decodedUnsplit = await decodeSinglePartArchive(unsplit.parts[0])
    assert.deepEqual(decodedUnsplit.zipBytes, zipA.bytes)
  })

  it('splits oversized ZIP, hybrid_md, and plain text attachments semantically while protecting unsplittable binaries', async () => {
    // 1. Settings clamping for maxAttachmentSizeMb
    assert.equal(sanitizeSettings({ maxAttachmentSizeMb: -5 }).maxAttachmentSizeMb, 0)
    assert.equal(sanitizeSettings({ maxAttachmentSizeMb: 9999 }).maxAttachmentSizeMb, 500)
    assert.equal(sanitizeSettings({ maxAttachmentSizeMb: 20 }).maxAttachmentSizeMb, 20)

    const makeNoise = (seed: number, len: number) => {
      const out = new Uint8Array(len)
      let x = seed >>> 0
      for (let i = 0; i < len; i++) {
        x = (Math.imul(x, 1664525) + 1013904223) >>> 0
        out[i] = (x >>> 24) & 0xff
      }
      return out
    }

    // 2. ZIP mode: 4 incompressible ~30 KB entries with 64 KB limit -> multiple independent readable ZIPs
    const entries = [1, 2, 3, 4].map((n) => ({
      relativePath: `pkg/mod_${n}.bin`,
      bytes: makeNoise(n * 17, 30_000),
      isBinary: true,
      isMedia: true,
      isSensitive: false,
      mimeType: 'application/octet-stream',
      language: 'plaintext'
    }))
    const splitZip = await buildRestoreAttachments(entries, 'zip', 'project.zip', undefined, undefined, {
      maxAttachmentBytes: 64 * 1024,
      zipBuildOptions: { deflateRaw: nodeDeflate }
    })
    assert.ok(splitZip.attachments.length >= 2)
    const recoveredPaths = new Set<string>()
    for (const att of splitZip.attachments) {
      assert.ok(att.fileName.endsWith('.zip'))
      assert.ok(att.bytes.byteLength <= 64 * 1024, `${att.fileName} exceeded 64 KB: ${att.bytes.byteLength}`)
      const unpacked = await readZipArchive(att.bytes, { inflateRaw: nodeInflate })
      for (const u of unpacked) recoveredPaths.add(u.relativePath)
    }
    assert.equal(recoveredPaths.size, 4)

    // 3. ZIP mode: single unsplittable binary exceeding limit -> explicit error, never corrupt or drop
    await assert.rejects(
      () =>
        buildRestoreAttachments(
          [
            {
              relativePath: 'docs/huge.pdf',
              bytes: makeNoise(99, 80_000),
              isBinary: true,
              isMedia: true,
              isSensitive: false,
              mimeType: 'application/pdf',
              language: 'pdf'
            }
          ],
          'zip',
          '',
          undefined,
          undefined,
          { maxAttachmentBytes: 40 * 1024, zipBuildOptions: { deflateRaw: nodeDeflate } }
        ),
      /docs\/huge\.pdf/
    )

    // 4. Hybrid mode: large code files split cleanly into multiple <=6 KB Markdown files + intact PNG
    const textEntries = [1, 2, 3, 4].map((n) => {
      const code = Array.from({ length: 80 }, (_, idx) => `export const line_${n}_${idx} = "数据_${idx}"`).join('\n')
      return {
        relativePath: `src/file_${n}.ts`,
        bytes: new TextEncoder().encode(code),
        isBinary: false,
        isMedia: false,
        isSensitive: false,
        mimeType: 'text/plain',
        language: 'ts',
        textContent: code
      }
    })
    const smallPng = {
      relativePath: 'assets/logo.png',
      bytes: new Uint8Array([0x89, 0x50, 0x4e, 0x47, ...makeNoise(7, 512)]),
      isBinary: true,
      isMedia: true,
      isSensitive: false,
      mimeType: 'image/png',
      language: 'plaintext'
    }
    const hybridSplit = await buildRestoreAttachments(
      [...textEntries, smallPng],
      'hybrid_md',
      'bundle',
      undefined,
      undefined,
      {
        maxAttachmentBytes: 6 * 1024
      }
    )
    const mdAtts = hybridSplit.attachments.filter((a) => a.fileName.endsWith('.md'))
    const pngAtts = hybridSplit.attachments.filter((a) => a.fileName.endsWith('.png'))
    assert.ok(mdAtts.length >= 2)
    assert.equal(pngAtts.length, 1)
    for (const m of mdAtts) {
      assert.ok(m.bytes.byteLength <= 6 * 1024, `${m.fileName} exceeded 6 KB: ${m.bytes.byteLength}`)
    }

    // 5. Plain text split: respects UTF-8 byte budget & newline boundaries with lossless roundtrip
    const multilineCn = Array.from({ length: 120 }, (_, i) => `第${i + 1}行：日志记录用于校验无损按行切分`).join('\n')
    const textParts = splitPlainTextAttachment(multilineCn, 'app.log', 1024)
    assert.ok(textParts.length >= 2)
    for (const p of textParts) {
      assert.ok(p.bytes.byteLength <= 1024)
    }
    const rejoined = textParts.map((p) => new TextDecoder().decode(p.bytes)).join('')
    assert.equal(rejoined, multilineCn)
  })

  it('preserves directory tree, media mapping, strict byte budget, and unique ZIP split names under tight limits', async () => {
    // 1. Tight Markdown limit where Directory Tree + Media Mapping exceeds 70% of single chunk
    const manyFiles = Array.from({ length: 30 }, (_, idx) => {
      const p = `packages/module-${String(idx).padStart(2, '0')}/deeply/nested/component_${idx}.ts`
      const text = `export const id_${idx} = ${idx}\n`
      return {
        relativePath: p,
        bytes: new TextEncoder().encode(text),
        isBinary: false,
        isMedia: false,
        isSensitive: false,
        mimeType: 'text/plain',
        language: 'ts',
        textContent: text
      }
    })
    const longFencePath = `packages/very/long/path/${'segment_'.repeat(18)}doc.md`
    const longFenceBody = Array.from(
      { length: 40 },
      (_, idx) => `line_${idx}: \`\`\`\`\`code_${idx}\`\`\`\`\` payload_${'x'.repeat(24)}`
    ).join('\n')
    manyFiles.push({
      relativePath: longFencePath,
      bytes: new TextEncoder().encode(longFenceBody),
      isBinary: false,
      isMedia: false,
      isSensitive: false,
      mimeType: 'text/markdown',
      language: 'markdown',
      textContent: longFenceBody
    })
    const companionPng = {
      relativePath: 'assets/preview_diagram.png',
      bytes: new Uint8Array([0x89, 0x50, 0x4e, 0x47, 1, 2, 3, 4]),
      isBinary: true,
      isMedia: true,
      isSensitive: false,
      mimeType: 'image/png',
      language: 'plaintext'
    }

    const mdLimit = 2048
    const outMd = await buildRestoreAttachments(
      [...manyFiles, companionPng],
      'hybrid_md',
      'tight',
      undefined,
      undefined,
      {
        maxAttachmentBytes: mdLimit
      }
    )
    const mdParts = outMd.attachments.filter((a) => a.fileName.endsWith('.md'))
    assert.ok(mdParts.length >= 3)
    let combinedMd = ''
    for (const part of mdParts) {
      assert.ok(part.bytes.byteLength <= mdLimit, `${part.fileName} exceeded ${mdLimit} B: ${part.bytes.byteLength}`)
      combinedMd += `${new TextDecoder().decode(part.bytes)}\n`
    }
    assert.ok(combinedMd.includes('## Directory Tree'), 'Directory Tree must never be dropped')
    assert.ok(combinedMd.includes('## Companion Media & Binary Attachments'), 'Media mapping must never be dropped')
    assert.ok(combinedMd.includes('preview_diagram.png'))
    assert.ok(combinedMd.includes('component_29.ts'))

    // 2. ZIP single-file text split must not collide with pre-existing `*_partXofY.*` siblings
    let rng = 0x12345678
    const nextChar = () => {
      rng = (Math.imul(rng, 1664525) + 1013904223) >>> 0
      const alphabet = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789!@#$%^&*()_+-='
      return alphabet[(rng >>> 24) % alphabet.length]
    }
    const pseudoRandomText = Array.from({ length: 420 }, (_, i) => {
      let body = ''
      for (let k = 0; k < 44; k++) body += nextChar()
      return `r${i}:${body}`
    }).join('\n')
    const zipEntries = [
      {
        relativePath: 'src/big.txt',
        bytes: new TextEncoder().encode(pseudoRandomText),
        isBinary: false,
        isMedia: false,
        isSensitive: false,
        mimeType: 'text/plain',
        language: 'plaintext',
        textContent: pseudoRandomText
      },
      {
        relativePath: 'src/big_part1of2.txt',
        bytes: new TextEncoder().encode('ORIGINAL_SIBLING_1\n'),
        isBinary: false,
        isMedia: false,
        isSensitive: false,
        mimeType: 'text/plain',
        language: 'plaintext',
        textContent: 'ORIGINAL_SIBLING_1\n'
      },
      {
        relativePath: 'src/big_part2of2.txt',
        bytes: new TextEncoder().encode('ORIGINAL_SIBLING_2\n'),
        isBinary: false,
        isMedia: false,
        isSensitive: false,
        mimeType: 'text/plain',
        language: 'plaintext',
        textContent: 'ORIGINAL_SIBLING_2\n'
      }
    ]
    const zipLimit = 7 * 1024
    const outZip = await buildRestoreAttachments(zipEntries, 'zip', 'collide.zip', undefined, undefined, {
      maxAttachmentBytes: zipLimit,
      zipBuildOptions: { deflateRaw: nodeDeflate }
    })
    assert.ok(outZip.attachments.length >= 2)
    const allRecovered = new Map<string, string>()
    for (const att of outZip.attachments) {
      assert.ok(att.bytes.byteLength <= zipLimit, `${att.fileName} exceeded ${zipLimit} B: ${att.bytes.byteLength}`)
      const unpacked = await readZipArchive(att.bytes, { inflateRaw: nodeInflate })
      for (const f of unpacked) {
        assert.equal(allRecovered.has(f.relativePath), false, `Duplicate path inside split ZIPs: ${f.relativePath}`)
        allRecovered.set(f.relativePath, f.textContent ?? '')
      }
    }
    assert.equal(allRecovered.get('src/big_part1of2.txt'), 'ORIGINAL_SIBLING_1\n')
    assert.equal(allRecovered.get('src/big_part2of2.txt'), 'ORIGINAL_SIBLING_2\n')
    const splitBigParts = [...allRecovered.entries()]
      .filter(([p]) => p.startsWith('src/big') && p !== 'src/big_part1of2.txt' && p !== 'src/big_part2of2.txt')
      .sort(([a], [b]) => a.localeCompare(b))
    assert.ok(splitBigParts.length >= 2)
    assert.equal(splitBigParts.map(([, txt]) => txt).join(''), pseudoRandomText)
  })

  it('persists multipart reassembly across service worker restarts, preserves intent, and cleans up on completion/error/cancel/TTL/LRU', async () => {
    const makeNoise = (seed: number, len: number) => {
      const out = new Uint8Array(len)
      let x = seed >>> 0
      for (let i = 0; i < len; i++) {
        x = (Math.imul(x, 1664525) + 1013904223) >>> 0
        out[i] = (x >>> 24) & 0xff
      }
      return out
    }

    const backend = new MemoryReassemblyBackend()
    const raw = makeNoise(42, 130 * 1024)
    const { parts } = await encodeArchiveParts(raw, { name: 'cross-surface.zip', partRawBytes: 64 * 1024 })
    assert.equal(parts.length, 3)

    // Simulate Part 1 arriving from content script (quick_inject) before MV3 service worker suspension
    const workerBeforeSuspend = new ArchiveReassemblyStore(backend)
    const t0 = 1_700_000_000_000
    const p1 = await workerBeforeSuspend.pushText(parts[0], {
      intent: 'quick_inject',
      restoreMode: 'hybrid_md',
      customName: 'custom-out',
      tabId: 77,
      now: t0
    })
    assert.equal(p1.complete, false)
    assert.deepEqual(p1.summary.receivedParts, [1])
    assert.equal(p1.summary.intent, 'quick_inject')
    assert.equal(p1.summary.restoreMode, 'hybrid_md')
    assert.equal(p1.summary.customName, 'custom-out')
    assert.equal(backend.getTransferCount(), 1)
    assert.equal(backend.getPartCount(), 1)

    // Simulate MV3 service worker waking up fresh with a brand-new ArchiveReassemblyStore instance
    const workerAfterWake = new ArchiveReassemblyStore(backend)
    const pendingAfterWake = await workerAfterWake.getPending(undefined, t0 + 1000)
    assert.ok(pendingAfterWake)
    assert.equal(pendingAfterWake.name, 'cross-surface.zip')
    assert.equal(pendingAfterWake.intent, 'quick_inject')
    assert.equal(pendingAfterWake.restoreMode, 'hybrid_md')
    assert.equal(pendingAfterWake.customName, 'custom-out')
    assert.equal(pendingAfterWake.tabId, 77)

    // Part 2 & Part 3 arrive via #btn-multipart-next (omitting intent -> inherits quick_inject)
    const p2 = await workerAfterWake.pushText(parts[1], { now: t0 + 2000 })
    assert.equal(p2.complete, false)
    assert.equal(p2.summary.intent, 'quick_inject')
    assert.deepEqual(p2.summary.receivedParts, [1, 2])

    const p3 = await workerAfterWake.pushText(parts[2], { now: t0 + 3000 })
    assert.equal(p3.complete, true)
    assert.equal(p3.summary.intent, 'quick_inject')
    assert.equal(p3.summary.restoreMode, 'hybrid_md')
    assert.equal(p3.summary.customName, 'custom-out')
    assert.ok(p3.zipBytes)
    assert.equal(sha256HexSync(p3.zipBytes), sha256HexSync(raw))
    // Must immediately clear transfer and part records after SHA-256 verification
    assert.equal(backend.getTransferCount(), 0)
    assert.equal(backend.getPartCount(), 0)

    // SHA-256 mismatch must reject AND immediately delete persisted part records
    const lines = parts[2].split('\n')
    const flipped = lines[2][0] === 'A' ? 'B' : 'A'
    const tamperedPart3 = [lines[0], lines[1], `${flipped}${lines[2].slice(1)}`, lines[3]].join('\n')
    await workerAfterWake.pushText(parts[0], { intent: 'workbench_load', now: t0 + 4000 })
    await workerAfterWake.pushText(parts[1], { now: t0 + 4100 })
    await assert.rejects(() => workerAfterWake.pushText(tamperedPart3, { now: t0 + 4200 }), /SHA-256 mismatch/)
    assert.equal(backend.getTransferCount(), 0)
    assert.equal(backend.getPartCount(), 0)

    // Size mismatch must reject AND immediately delete persisted part records
    const truncatedPart3 = [lines[0], lines[1], lines[2].slice(0, 16), lines[3]].join('\n')
    await workerAfterWake.pushText(parts[0], { intent: 'workbench_load', now: t0 + 5000 })
    await workerAfterWake.pushText(parts[1], { now: t0 + 5100 })
    await assert.rejects(() => workerAfterWake.pushText(truncatedPart3, { now: t0 + 5200 }), /size mismatch/)
    assert.equal(backend.getTransferCount(), 0)
    assert.equal(backend.getPartCount(), 0)

    // LRU cap (MAX_PENDING_TRANSFERS = 4) and TTL expiration (PENDING_TRANSFER_TTL_MS = 10 min)
    for (let i = 0; i < MAX_PENDING_TRANSFERS + 1; i++) {
      const multi = await encodeArchiveParts(makeNoise(100 + i, 130 * 1024), {
        name: `lru_${i}.zip`,
        partRawBytes: 64 * 1024
      })
      await workerAfterWake.pushText(multi.parts[0], { intent: 'workbench_load', now: t0 + 10_000 + i * 100 })
    }
    assert.equal(backend.getTransferCount(), MAX_PENDING_TRANSFERS)
    assert.equal(backend.getPartCount(), MAX_PENDING_TRANSFERS)

    // Advancing beyond TTL prunes all expired transfers & parts
    const expiredCheck = await workerAfterWake.getPending(undefined, t0 + 10_000 + PENDING_TRANSFER_TTL_MS + 10_000)
    assert.equal(expiredCheck, null)
    assert.equal(backend.getTransferCount(), 0)
    assert.equal(backend.getPartCount(), 0)

    // Explicit clear removes pending transfer & parts
    await workerAfterWake.pushText(parts[0], { intent: 'quick_inject', now: t0 + 20_000 })
    assert.equal(backend.getTransferCount(), 1)
    await workerAfterWake.clear()
    assert.equal(backend.getTransferCount(), 0)
    assert.equal(backend.getPartCount(), 0)
  })

  it('unifies sidepanel into Workbench and Settings tabs without duplicate controls or local reassemblers', () => {
    const html = fs.readFileSync(path.resolve(process.cwd(), 'browser-extension/src/sidepanel/index.html'), 'utf8')
    const contentTs = fs.readFileSync(path.resolve(process.cwd(), 'browser-extension/src/content/index.ts'), 'utf8')
    const sidepanelTs = fs.readFileSync(path.resolve(process.cwd(), 'browser-extension/src/sidepanel/main.ts'), 'utf8')

    // Exactly two top-level tabs: pack (Workbench) and settings
    const tabMatches = [...html.matchAll(/data-tab="([^"]+)"/g)].map((m) => m[1])
    assert.deepEqual(tabMatches, ['pack', 'settings'])

    // #bc-paste-wrap collapsed by default behind toggle
    assert.match(html, /id="bc-paste-wrap"\s+class="[^"]*\bhidden\b[^"]*"/)
    assert.match(html, /id="btn-toggle-manual-paste"/)
    assert.match(html, /aria-expanded="false"/)

    // Removed legacy tab 2 and duplicate restore mode / routing controls
    for (const removedId of [
      'panel-text',
      'set-restore-mode',
      'text-bc-hint',
      'btn-text-to-tree',
      'btn-text-bc-zip',
      'btn-text-bc-md'
    ]) {
      assert.equal(html.includes(`id="${removedId}"`), false, `Expected #${removedId} to be removed`)
    }

    // Inline plain-text controls & single restore mode exist in Workbench
    for (const requiredId of [
      'btn-clip-quick-inject',
      'btn-paste-bc',
      'mode-segmented',
      'text-custom-name',
      'text-ext-select',
      'btn-inject-text',
      'btn-download-text',
      'btn-multipart-next',
      'btn-multipart-cancel'
    ]) {
      assert.ok(html.includes(`id="${requiredId}"`), `Expected #${requiredId} to exist in sidepanel HTML`)
    }

    // No local ArchivePartReassembler in content script or sidepanel
    assert.equal(contentTs.includes('ArchivePartReassembler'), false)
    assert.equal(sidepanelTs.includes('ArchivePartReassembler'), false)
  })
})
