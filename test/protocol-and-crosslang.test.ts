import * as assert from 'node:assert/strict'
import * as fs from 'node:fs'
import * as path from 'node:path'
import { describe, it } from 'node:test'
import * as zlib from 'node:zlib'
import {
  ArchiveReassemblyStore,
  MemoryReassemblyBackend
} from '../browser-extension/src/background/archiveReassemblyStore'
import { chatgptAdapter } from '../browser-extension/src/content/adapters/chatgpt'
import { genericAdapter } from '../browser-extension/src/content/adapters/generic'
import { resolveSiteAdapter } from '../browser-extension/src/content/adapters/registry'
import type { SiteAdapter } from '../browser-extension/src/content/adapters/types'
import { workbuddyCnAdapter } from '../browser-extension/src/content/adapters/workbuddy'
import {
  buildAttributeFilter,
  buildChannelOrder,
  OVERLAY_HOST_ID,
  waitForAttachmentConfirmation
} from '../browser-extension/src/content/delivery'
import {
  buildRestoreAttachments,
  restoreZipBytesToAttachments,
  splitPlainTextAttachment
} from '../browser-extension/src/shared/archiveRestore'
import {
  loadSettings,
  loadSiteStrategies,
  sanitizeSettings,
  saveSettings,
  saveSiteStrategy
} from '../browser-extension/src/shared/settings'
import {
  decodeSinglePartArchive,
  encodeArchiveParts,
  MAX_PENDING_TRANSFERS,
  PENDING_TRANSFER_TTL_MS,
  probeArchiveEnvelope,
  sha256HexSync
} from '../protocol/ts/archiveEnvelope'
import { parseBlockClipText } from '../protocol/ts/blockclipParser'
import {
  getMimeType,
  hasRealExtension,
  inferArchiveFileName,
  makeTextFileName,
  NON_FILE_EXTENSION_TLDS,
  sanitizeBaseName
} from '../protocol/ts/fileNaming'
import { estimateEntryTokens, estimateTokens, formatTokens } from '../protocol/ts/tokenEstimator'
import {
  assembleZipArchive,
  buildZipArchive,
  calculateZipArchiveSize,
  prepareZipEntries
} from '../protocol/ts/zipBuilder'
import { readZipArchive, readZipManifest } from '../protocol/ts/zipReader'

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

  it('validates Chrome & Firefox manifests have clipboardRead/Write and nativeMessaging permissions', () => {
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
      assert.ok(m.permissions.includes('nativeMessaging'))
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

  it('persists and reloads browser extension settings via chrome.storage.local Promise API', async () => {
    const store: Record<string, unknown> = {}
    const prevChrome = (globalThis as any).chrome
    ;(globalThis as any).chrome = {
      runtime: {},
      storage: {
        local: {
          async get(key: string) {
            return { [key]: store[key] }
          },
          async set(obj: Record<string, unknown>) {
            Object.assign(store, obj)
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

  it('cancels dangling File: header on ordinary prose and encodes unsplit archive when partRawBytes is 0', async () => {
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

  it('restores clean zip-mode archives via header manifest without inflating payloads and falls back when required', async () => {
    const codeBytes = new TextEncoder().encode('export const fastPath = true\n'.repeat(30))
    const pngBytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4])
    const svgBytes = new TextEncoder().encode('<svg xmlns="http://www.w3.org/2000/svg"></svg>')
    const wasmBytes = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00])
    const envBytes = new TextEncoder().encode('API_SECRET=super-secret-value\n')

    const cleanZip = await buildZipArchive(
      [
        { relativePath: 'demo/src/app.ts', content: codeBytes },
        { relativePath: 'demo/assets/logo.png', content: pngBytes },
        { relativePath: 'demo/assets/icon.svg', content: svgBytes },
        { relativePath: 'demo/bin/module.wasm', content: wasmBytes }
      ],
      { deflateRaw: nodeDeflate }
    )

    // Manifest accurately classifies paths without decompressing
    const manifest = readZipManifest(cleanZip.bytes)
    assert.equal(manifest.length, 4)
    const manifestByPath = new Map(manifest.map((e) => [e.relativePath, e]))
    assert.equal(manifestByPath.get('demo/src/app.ts')?.isMedia, false)
    assert.equal(manifestByPath.get('demo/src/app.ts')?.isSensitive, false)
    assert.equal(manifestByPath.get('demo/assets/logo.png')?.isMedia, true)
    assert.equal(manifestByPath.get('demo/assets/logo.png')?.isBinary, true)
    assert.equal(manifestByPath.get('demo/assets/icon.svg')?.isMedia, true)
    assert.equal(manifestByPath.get('demo/assets/icon.svg')?.isBinary, false)
    assert.equal(manifestByPath.get('demo/bin/module.wasm')?.isMedia, true)
    assert.equal(manifestByPath.get('demo/bin/module.wasm')?.isBinary, true)

    let inflateCalls = 0
    const failingInflateSpy = () => {
      inflateCalls++
      throw new Error('inflateRaw must not be called on zip pass-through path')
    }

    // 1. Clean archive in zip mode with excludeSensitive: false -> zero decompression calls, identical zipBytes reference
    const restored = await restoreZipBytesToAttachments(cleanZip.bytes, 'demo.zip', 'zip', false, '', {
      maxAttachmentBytes: 0,
      zipReadOptions: { inflateRaw: failingInflateSpy }
    })
    assert.equal(inflateCalls, 0)
    assert.equal(restored.attachments.length, 1)
    assert.equal(restored.attachments[0].bytes, cleanZip.bytes)
    assert.equal(restored.attachments[0].fileName, 'demo.zip')
    assert.equal(restored.attachments[0].mimeType, 'application/zip')
    assert.equal(restored.textFileCount, 1)
    assert.equal(restored.mediaFileCount, 3)
    assert.equal(restored.splitPartCount, 1)
    assert.equal(restored.summary, '完整目录树 ZIP (4 文件，含 3 媒体/非文本)')

    // Also verify DecompressionStream is not called when excludeSensitive is false and zipReadOptions is omitted
    const prevDecompressionStream = globalThis.DecompressionStream
    let dsCalls = 0
    ;(globalThis as unknown as { DecompressionStream: unknown }).DecompressionStream = class {
      constructor() {
        dsCalls++
        throw new Error('DecompressionStream must not be invoked on zip pass-through path')
      }
    }
    try {
      const restoredDefault = await restoreZipBytesToAttachments(cleanZip.bytes, 'demo.zip', 'zip', false, 'custom.md')
      assert.equal(dsCalls, 0)
      assert.equal(restoredDefault.attachments[0].bytes, cleanZip.bytes)
      assert.equal(restoredDefault.attachments[0].fileName, 'custom.zip')
    } finally {
      ;(globalThis as unknown as { DecompressionStream: unknown }).DecompressionStream = prevDecompressionStream
    }

    // With excludeSensitive: true, clean archive inflates to content-scan text entries, then reuses clean zipBytes
    let cleanScanInflateCalls = 0
    const cleanScanned = await restoreZipBytesToAttachments(cleanZip.bytes, 'demo.zip', 'zip', true, '', {
      maxAttachmentBytes: 0,
      zipReadOptions: {
        inflateRaw: (bytes) => {
          cleanScanInflateCalls++
          return nodeInflate(bytes)
        }
      }
    })
    assert.ok(cleanScanInflateCalls > 0)
    assert.equal(cleanScanned.attachments[0].bytes, cleanZip.bytes)

    // 2. Archive containing only sensitive entries (excludeSensitive: true) -> throws without inflating
    const onlySensitiveZip = await buildZipArchive([{ relativePath: 'demo/.env', content: envBytes }], {
      deflateRaw: nodeDeflate
    })
    await assert.rejects(
      () =>
        restoreZipBytesToAttachments(onlySensitiveZip.bytes, 'secret.zip', 'zip', true, '', {
          zipReadOptions: { inflateRaw: failingInflateSpy }
        }),
      /归档中没有可注入的非敏感文件/
    )
    assert.equal(inflateCalls, 0)

    // 3. Archive containing sensitive + clean entries (excludeSensitive: true) -> falls back & strips sensitive file
    const mixedZip = await buildZipArchive(
      [
        { relativePath: 'demo/src/app.ts', content: codeBytes },
        { relativePath: 'demo/.env', content: envBytes }
      ],
      { deflateRaw: nodeDeflate }
    )
    let fallbackInflateCalls = 0
    const countingInflate = (bytes: Uint8Array) => {
      fallbackInflateCalls++
      return nodeInflate(bytes)
    }
    const stripped = await restoreZipBytesToAttachments(mixedZip.bytes, 'mixed.zip', 'zip', true, '', {
      zipReadOptions: { inflateRaw: countingInflate },
      zipBuildOptions: { deflateRaw: nodeDeflate }
    })
    assert.ok(fallbackInflateCalls > 0)
    assert.equal(stripped.attachments.length, 1)
    assert.notEqual(stripped.attachments[0].bytes, mixedZip.bytes)
    const strippedEntries = await readZipArchive(stripped.attachments[0].bytes, { inflateRaw: nodeInflate })
    assert.deepEqual(
      strippedEntries.map((e) => e.relativePath),
      ['demo/src/app.ts']
    )

    // Same mixed archive with excludeSensitive: false -> stays on fast pass-through path
    const unstripped = await restoreZipBytesToAttachments(mixedZip.bytes, 'mixed.zip', 'zip', false, '', {
      zipReadOptions: { inflateRaw: failingInflateSpy }
    })
    assert.equal(inflateCalls, 0)
    assert.equal(unstripped.attachments[0].bytes, mixedZip.bytes)

    // 4. Archive exceeding maxAttachmentBytes -> falls back & splits into multiple ZIPs
    const makeNoise = (seed: number, len: number) => {
      const out = new Uint8Array(len)
      let x = seed >>> 0
      for (let i = 0; i < len; i++) {
        x = (Math.imul(x, 1664525) + 1013904223) >>> 0
        out[i] = (x >>> 24) & 0xff
      }
      return out
    }
    const oversizedZip = await buildZipArchive(
      [
        { relativePath: 'pack/a.bin', content: makeNoise(1, 20_000) },
        { relativePath: 'pack/b.bin', content: makeNoise(2, 20_000) }
      ],
      { deflateRaw: nodeDeflate }
    )
    const splitRestored = await restoreZipBytesToAttachments(oversizedZip.bytes, 'pack.zip', 'zip', true, '', {
      maxAttachmentBytes: 25_000,
      zipReadOptions: { inflateRaw: nodeInflate },
      zipBuildOptions: { deflateRaw: nodeDeflate }
    })
    assert.ok(splitRestored.attachments.length >= 2)
    for (const att of splitRestored.attachments) {
      assert.ok(att.bytes.byteLength <= 25_000)
    }

    // 5. hybrid_md mode -> falls back to full extraction
    const hybrid = await restoreZipBytesToAttachments(cleanZip.bytes, 'demo.zip', 'hybrid_md', true, '', {
      zipReadOptions: { inflateRaw: nodeInflate }
    })
    assert.equal(hybrid.attachments[0].mimeType, 'text/markdown')
    assert.equal(hybrid.attachments.length, 4)
  })

  it('matches buildZipArchive byte-for-byte with prepareZipEntries, calculateZipArchiveSize, and assembleZipArchive', async () => {
    const fixedNow = new Date(2026, 5, 15, 14, 30, 22)
    const inputs = [
      { relativePath: 'pkg/src/alpha.ts', content: 'export const alpha = "hello world"\n'.repeat(40) },
      { relativePath: 'pkg/src/alpha.ts', content: 'duplicate should be ignored\n' },
      { relativePath: 'pkg/assets/icon.png', content: new Uint8Array([0x89, 0x50, 0x4e, 0x47, 1, 2, 3, 4, 5, 6]) },
      { relativePath: 'pkg/README.md', content: '# Tiny\n' },
      { relativePath: 'pkg/中文/说明.txt', content: 'UTF-8 中文路径与内容校验\n'.repeat(25) }
    ]

    const prepared = await prepareZipEntries(inputs, { deflateRaw: nodeDeflate })
    assert.equal(prepared.length, 4)
    const expectedSize = calculateZipArchiveSize(prepared)
    const assembled = assembleZipArchive(prepared, { now: fixedNow })
    const built = await buildZipArchive(inputs, { deflateRaw: nodeDeflate, now: fixedNow })

    assert.equal(assembled.bytes.byteLength, expectedSize)
    assert.deepEqual(assembled.bytes, built.bytes)
    assert.equal(assembled.fileCount, built.fileCount)
    assert.equal(assembled.engine, built.engine)
  })

  it('deflates each compressible file at most once during multi-part ZIP splitting and single-archive fit', async () => {
    let seed = 0x51a7c0de
    const nextRand = () => {
      seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0
      return seed
    }

    const compressibleFiles = Array.from({ length: 24 }, (_, idx) => {
      const dir = `src/mod_${String(Math.floor(idx / 6)).padStart(2, '0')}`
      const rel = `${dir}/file_${String(idx).padStart(2, '0')}.ts`
      const lines = [`// module ${idx}`]
      for (let line = 0; line < 110; line++) {
        lines.push(`export const v_${idx}_${line} = "${nextRand().toString(36)}_${nextRand().toString(36)}"`)
      }
      const text = `${lines.join('\n')}\n`
      return {
        relativePath: rel,
        bytes: new TextEncoder().encode(text),
        isBinary: false,
        isMedia: false,
        isSensitive: false,
        mimeType: 'text/plain',
        language: 'ts',
        textContent: text
      }
    })

    // Add an already-compressed PNG and a <32B tiny file (neither should invoke deflateRaw)
    const pngFile = {
      relativePath: 'assets/logo.png',
      bytes: new Uint8Array([0x89, 0x50, 0x4e, 0x47, ...Array.from({ length: 128 }, (_, i) => i & 0xff)]),
      isBinary: true,
      isMedia: true,
      isSensitive: false,
      mimeType: 'image/png',
      language: 'plaintext'
    }
    const tinyFile = {
      relativePath: 'src/mod_00/tiny.txt',
      bytes: new TextEncoder().encode('ok\n'),
      isBinary: false,
      isMedia: false,
      isSensitive: false,
      mimeType: 'text/plain',
      language: 'plaintext',
      textContent: 'ok\n'
    }

    // Intentionally pass unsorted order to also verify sorted directory locality
    const allFiles = [...compressibleFiles.slice().reverse(), pngFile, tinyFile]

    let deflateCalls = 0
    const countingDeflate = (bytes: Uint8Array) => {
      deflateCalls++
      return nodeDeflate(bytes)
    }

    const zipLimit = 18 * 1024
    const splitRes = await buildRestoreAttachments(allFiles, 'zip', 'project.zip', undefined, undefined, {
      maxAttachmentBytes: zipLimit,
      zipBuildOptions: { deflateRaw: countingDeflate }
    })

    assert.ok(splitRes.attachments.length >= 3, `Expected >= 3 split ZIP parts, got ${splitRes.attachments.length}`)
    assert.equal(
      deflateCalls,
      compressibleFiles.length,
      `Expected each compressible file to be deflated at most once (${compressibleFiles.length}), got ${deflateCalls}`
    )

    const recoveredOrder: string[] = []
    const recoveredByPath = new Map<string, Uint8Array>()
    for (const att of splitRes.attachments) {
      assert.ok(att.bytes.byteLength <= zipLimit, `${att.fileName} exceeded ${zipLimit}: ${att.bytes.byteLength}`)
      const unpacked = await readZipArchive(att.bytes, { inflateRaw: nodeInflate })
      for (const entry of unpacked) {
        assert.equal(
          recoveredByPath.has(entry.relativePath),
          false,
          `Duplicate path across parts: ${entry.relativePath}`
        )
        recoveredByPath.set(entry.relativePath, entry.bytes)
        recoveredOrder.push(entry.relativePath)
      }
    }

    assert.equal(recoveredByPath.size, allFiles.length)
    const expectedOrder = allFiles.map((f) => f.relativePath).sort((a, b) => a.localeCompare(b))
    assert.deepEqual(recoveredOrder, expectedOrder)
    for (const original of allFiles) {
      assert.deepEqual(recoveredByPath.get(original.relativePath), original.bytes)
    }

    // Single-archive fit under a generous limit (without prebuiltZipBytes) also deflates each file at most once
    deflateCalls = 0
    const singleRes = await buildRestoreAttachments(allFiles, 'zip', 'project.zip', undefined, undefined, {
      maxAttachmentBytes: 2 * 1024 * 1024,
      zipBuildOptions: { deflateRaw: countingDeflate }
    })
    assert.equal(singleRes.attachments.length, 1)
    assert.equal(singleRes.splitPartCount, 1)
    assert.equal(deflateCalls, compressibleFiles.length)
  })

  it('enforces identical structural ZIP validation errors in readZipManifest, readZipArchive, and restoreZipBytesToAttachments', async () => {
    const baseZip = await buildZipArchive(
      [{ relativePath: 'src/index.ts', content: new TextEncoder().encode('export const ok = 1\n'.repeat(20)) }],
      { deflateRaw: nodeDeflate }
    )

    const findEocd = (buf: Uint8Array): number => {
      const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength)
      for (let pos = buf.byteLength - 22; pos >= 0; pos--) {
        if (view.getUint32(pos, true) === 0x06054b50) return pos
      }
      return -1
    }

    const assertSameError = async (badBytes: Uint8Array, expectedPattern: RegExp) => {
      let manifestErr: Error | undefined
      try {
        readZipManifest(badBytes)
      } catch (err) {
        manifestErr = err as Error
      }
      assert.ok(manifestErr, 'readZipManifest should throw')
      assert.match(manifestErr.message, expectedPattern)

      let archiveErr: Error | undefined
      try {
        await readZipArchive(badBytes, { inflateRaw: nodeInflate })
      } catch (err) {
        archiveErr = err as Error
      }
      assert.ok(archiveErr, 'readZipArchive should throw')
      assert.equal(archiveErr.message, manifestErr.message)

      let restoreErr: Error | undefined
      try {
        await restoreZipBytesToAttachments(badBytes, 'bad.zip', 'zip', true, '', {
          zipReadOptions: { inflateRaw: nodeInflate }
        })
      } catch (err) {
        restoreErr = err as Error
      }
      assert.ok(restoreErr, 'restoreZipBytesToAttachments should throw')
      assert.equal(restoreErr.message, manifestErr.message)
    }

    // 1. Truncated buffer
    await assertSameError(new Uint8Array(10), /ZIP buffer too small/)

    // 2. Missing EOCD signature
    const noEocd = baseZip.bytes.slice()
    const eocdPos = findEocd(noEocd)
    assert.ok(eocdPos >= 0)
    noEocd[eocdPos] = 0x00
    await assertSameError(noEocd, /EOCD signature not found/)

    // 3. ZIP64 EOCD
    const zip64Eocd = baseZip.bytes.slice()
    new DataView(zip64Eocd.buffer).setUint16(eocdPos + 10, 0xffff, true)
    await assertSameError(zip64Eocd, /ZIP64/)

    // Locate central directory offset for per-entry mutations
    const baseView = new DataView(baseZip.bytes.buffer, baseZip.bytes.byteOffset, baseZip.bytes.byteLength)
    const centralOffset = baseView.getUint32(eocdPos + 16, true)

    // 4. Out-of-bounds central directory
    const badCentralBounds = baseZip.bytes.slice()
    new DataView(badCentralBounds.buffer).setUint32(eocdPos + 12, badCentralBounds.byteLength + 100, true)
    await assertSameError(badCentralBounds, /central directory out of bounds/)

    // 5. Encrypted entry
    const encryptedZip = baseZip.bytes.slice()
    new DataView(encryptedZip.buffer).setUint16(centralOffset + 8, 0x0001, true)
    await assertSameError(encryptedZip, /加密 ZIP 条目/)

    // 6. ZIP64 entry
    const zip64Entry = baseZip.bytes.slice()
    new DataView(zip64Entry.buffer).setUint32(centralOffset + 24, 0xffffffff, true)
    await assertSameError(zip64Entry, /ZIP64 条目/)

    // 7. Invalid local header signature
    const badLocalSig = baseZip.bytes.slice()
    badLocalSig[0] = 0x00
    await assertSameError(badLocalSig, /Invalid ZIP local file header/)

    // 8. Entry data out of bounds
    const badDataEnd = baseZip.bytes.slice()
    new DataView(badDataEnd.buffer).setUint32(centralOffset + 20, badDataEnd.byteLength + 50, true)
    await assertSameError(badDataEnd, /ZIP entry data out of bounds/)

    // 9. Declared uncompressed total exceeds 128 MB safety limit
    const overLimit = baseZip.bytes.slice()
    new DataView(overLimit.buffer).setUint32(centralOffset + 24, 128 * 1024 * 1024 + 1, true)
    await assertSameError(overLimit, /exceeds safety limit/)

    // 10. Unsupported compression method
    const badMethod = baseZip.bytes.slice()
    new DataView(badMethod.buffer).setUint16(centralOffset + 10, 99, true)
    await assertSameError(badMethod, /Unsupported ZIP compression method 99/)
  })
})

describe('Attachment Confirmation Incremental MutationObserver', () => {
  class MiniText {
    readonly nodeType = 3
    parentElement: MiniElement | null = null
    parentNode: MiniElement | null = null
    nextSibling: MiniNode | null = null
    private _value: string
    readonly ownerDocument: MiniDocument

    constructor(doc: MiniDocument, value: string) {
      this.ownerDocument = doc
      this._value = value
    }

    get nodeValue(): string {
      return this._value
    }

    set nodeValue(next: string) {
      const prev = this._value
      this._value = next
      this.ownerDocument._notify({
        type: 'characterData',
        target: this,
        addedNodes: [],
        removedNodes: [],
        attributeName: null,
        oldValue: prev
      })
    }
  }

  class MiniElement {
    readonly nodeType = 1
    readonly tagName: string
    readonly ownerDocument: MiniDocument
    parentElement: MiniElement | null = null
    parentNode: MiniElement | null = null
    nextSibling: MiniNode | null = null
    private children: MiniNode[] = []
    private attrs = new Map<string, string>()

    constructor(doc: MiniDocument, tagName: string) {
      this.ownerDocument = doc
      this.tagName = tagName.toUpperCase()
    }

    get id(): string {
      return this.attrs.get('id') ?? ''
    }

    set id(val: string) {
      this.setAttribute('id', val)
    }

    get className(): string {
      return this.attrs.get('class') ?? ''
    }

    set className(val: string) {
      this.setAttribute('class', val)
    }

    get firstChild(): MiniNode | null {
      return this.children[0] ?? null
    }

    get childNodes(): MiniNode[] {
      return this.children
    }

    getAttribute(name: string): string | null {
      return this.attrs.get(name.toLowerCase()) ?? null
    }

    setAttribute(name: string, value: string, silent = false): void {
      const lower = name.toLowerCase()
      this.attrs.set(lower, value)
      if (!silent) {
        this.ownerDocument._notify({
          type: 'attributes',
          target: this,
          addedNodes: [],
          removedNodes: [],
          attributeName: lower,
          oldValue: null
        })
      }
    }

    private _relinkSiblings(): void {
      for (let i = 0; i < this.children.length; i++) {
        this.children[i].nextSibling = this.children[i + 1] ?? null
      }
    }

    appendChild<T extends MiniNode>(child: T, silent = false): T {
      if (child.parentElement) {
        child.parentElement.removeChild(child, true)
      }
      child.parentElement = this
      child.parentNode = this
      this.children.push(child)
      this._relinkSiblings()
      if (!silent) {
        this.ownerDocument._notify({
          type: 'childList',
          target: this,
          addedNodes: [child],
          removedNodes: [],
          attributeName: null,
          oldValue: null
        })
      }
      return child
    }

    appendChildrenBatch(nodes: MiniNode[], removed: MiniNode[] = []): void {
      for (const rem of removed) {
        this.removeChild(rem, true)
      }
      for (const child of nodes) {
        if (child.parentElement) child.parentElement.removeChild(child, true)
        child.parentElement = this
        child.parentNode = this
        this.children.push(child)
      }
      this._relinkSiblings()
      this.ownerDocument._notify({
        type: 'childList',
        target: this,
        addedNodes: nodes,
        removedNodes: removed,
        attributeName: null,
        oldValue: null
      })
    }

    removeChild<T extends MiniNode>(child: T, silent = false): T {
      const idx = this.children.indexOf(child)
      if (idx >= 0) {
        this.children.splice(idx, 1)
        child.parentElement = null
        child.parentNode = null
        child.nextSibling = null
        this._relinkSiblings()
        if (!silent) {
          this.ownerDocument._notify({
            type: 'childList',
            target: this,
            addedNodes: [],
            removedNodes: [child],
            attributeName: null,
            oldValue: null
          })
        }
      }
      return child
    }

    contains(node: MiniNode | null): boolean {
      let cur: MiniNode | null = node
      while (cur) {
        if (cur === this) return true
        cur = cur.parentElement
      }
      return false
    }

    matches(selectorList: string): boolean {
      return selectorList
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean)
        .some((sel) => this._matchesComplex(sel))
    }

    private _matchesComplex(selector: string): boolean {
      const parts = selector.split(/\s+/).filter(Boolean)
      if (parts.length === 0) return false
      if (!this._matchesCompound(parts[parts.length - 1])) return false
      let ancestor = this.parentElement
      for (let i = parts.length - 2; i >= 0; i--) {
        let found = false
        while (ancestor) {
          if (ancestor._matchesCompound(parts[i])) {
            found = true
            ancestor = ancestor.parentElement
            break
          }
          ancestor = ancestor.parentElement
        }
        if (!found) return false
      }
      return true
    }

    private _matchesCompound(compound: string): boolean {
      let rest = compound
      const tagMatch = rest.match(/^[a-zA-Z][\w-]*/)
      if (tagMatch) {
        if (this.tagName !== tagMatch[0].toUpperCase()) return false
        rest = rest.slice(tagMatch[0].length)
      }
      while (rest.length > 0) {
        if (rest.startsWith('#')) {
          const m = rest.match(/^#([\w-]+)/)
          if (!m || this.id !== m[1]) return false
          rest = rest.slice(m[0].length)
        } else if (rest.startsWith('.')) {
          const m = rest.match(/^\.([\w-]+)/)
          if (!m) return false
          const classes = this.className.split(/\s+/).filter(Boolean)
          if (!classes.includes(m[1])) return false
          rest = rest.slice(m[0].length)
        } else if (rest.startsWith('[')) {
          const m = rest.match(/^\[([\w-]+)(?:(\*?=)"((?:\\.|[^"\\])*)"(?:\s+(i))?)?\]/)
          if (!m) return false
          const [, attr, op, rawVal, flags] = m
          const actual = this.getAttribute(attr)
          if (actual === null) return false
          if (op) {
            const expected = rawVal.replace(/\\"/g, '"').replace(/\\\\/g, '\\')
            const a = flags === 'i' ? actual.toLowerCase() : actual
            const b = flags === 'i' ? expected.toLowerCase() : expected
            if (op === '=' && a !== b) return false
            if (op === '*=' && !a.includes(b)) return false
          }
          rest = rest.slice(m[0].length)
        } else {
          return false
        }
      }
      return true
    }

    closest(selector: string): MiniElement | null {
      let cur: MiniElement | null = this
      while (cur) {
        if (cur.matches(selector)) return cur
        cur = cur.parentElement
      }
      return null
    }

    querySelectorAll(selector: string): MiniElement[] {
      this.ownerDocument.querySelectorAllCalls++
      const out: MiniElement[] = []
      const walk = (el: MiniElement) => {
        for (const child of el.childNodes) {
          if (child.nodeType === 1) {
            const childEl = child as MiniElement
            if (childEl.matches(selector)) out.push(childEl)
            walk(childEl)
          }
        }
      }
      walk(this)
      return out
    }
  }

  type MiniNode = MiniElement | MiniText

  interface MiniRecord {
    type: 'childList' | 'attributes' | 'characterData'
    target: MiniNode
    addedNodes: MiniNode[]
    removedNodes: MiniNode[]
    attributeName: string | null
    oldValue: string | null
  }

  class MiniDocument {
    readonly body: MiniElement
    treeWalkerCalls = 0
    treeWalkerVisitedNodes = 0
    querySelectorAllCalls = 0
    observerCallbacks = 0
    lastObserveOptions: MutationObserverInit | null = null
    activeObservers = new Set<{
      target: MiniElement
      options: MutationObserverInit
      callback: MutationCallback
      pending: MiniRecord[]
      scheduled: boolean
    }>()

    constructor() {
      this.body = new MiniElement(this, 'body')
    }

    createElement(tag: string): MiniElement {
      return new MiniElement(this, tag)
    }

    createTextNode(text: string): MiniText {
      return new MiniText(this, text)
    }

    createTreeWalker(
      root: MiniElement,
      whatToShow: number,
      filter?: { acceptNode: (node: MiniNode) => number }
    ): { nextNode: () => MiniNode | null } {
      this.treeWalkerCalls++
      const collected: MiniNode[] = []
      const walk = (el: MiniElement) => {
        for (const child of el.childNodes) {
          this.treeWalkerVisitedNodes++
          const isEl = child.nodeType === 1
          const isText = child.nodeType === 3
          const showMatch = (isEl && (whatToShow & 1) !== 0) || (isText && (whatToShow & 4) !== 0)
          if (!showMatch) {
            if (isEl) walk(child as MiniElement)
            continue
          }
          const decision = filter ? filter.acceptNode(child) : 1
          if (decision === 2) {
            // FILTER_REJECT: skip this node and its entire subtree
            continue
          }
          if (decision === 1) {
            collected.push(child)
          }
          if (isEl) walk(child as MiniElement)
        }
      }
      walk(root)
      let idx = 0
      return {
        nextNode: () => (idx < collected.length ? collected[idx++] : null)
      }
    }

    _notify(record: MiniRecord): void {
      for (const obs of this.activeObservers) {
        if (!obs.target.contains(record.target)) continue
        if (record.type === 'childList' && !obs.options.childList) continue
        if (record.type === 'characterData' && !obs.options.characterData) continue
        if (record.type === 'attributes') {
          if (!obs.options.attributes) continue
          if (
            obs.options.attributeFilter &&
            record.attributeName &&
            !obs.options.attributeFilter.includes(record.attributeName)
          ) {
            continue
          }
        }
        obs.pending.push(record)
        if (!obs.scheduled) {
          obs.scheduled = true
          queueMicrotask(() => {
            obs.scheduled = false
            if (!this.activeObservers.has(obs) || obs.pending.length === 0) return
            const batch = obs.pending.splice(0, obs.pending.length)
            this.observerCallbacks++
            obs.callback(batch as unknown as MutationRecord[], {} as MutationObserver)
          })
        }
      }
    }
  }

  function withMiniDom<T>(doc: MiniDocument, fn: () => Promise<T>): Promise<T> {
    const prevMO = (globalThis as any).MutationObserver
    const prevNF = (globalThis as any).NodeFilter

    class MockMutationObserver {
      private entry: {
        target: MiniElement
        options: MutationObserverInit
        callback: MutationCallback
        pending: MiniRecord[]
        scheduled: boolean
      } | null = null

      constructor(private readonly callback: MutationCallback) {}

      observe(target: Node, options: MutationObserverInit): void {
        doc.lastObserveOptions = options
        this.entry = {
          target: target as unknown as MiniElement,
          options,
          callback: this.callback,
          pending: [],
          scheduled: false
        }
        doc.activeObservers.add(this.entry)
      }

      disconnect(): void {
        if (this.entry) {
          doc.activeObservers.delete(this.entry)
          this.entry.pending.length = 0
          this.entry = null
        }
      }
    }

    ;(globalThis as any).MutationObserver = MockMutationObserver
    ;(globalThis as any).NodeFilter = {
      SHOW_ELEMENT: 1,
      SHOW_TEXT: 4,
      FILTER_ACCEPT: 1,
      FILTER_REJECT: 2,
      FILTER_SKIP: 3
    }

    return fn().finally(() => {
      ;(globalThis as any).MutationObserver = prevMO
      ;(globalThis as any).NodeFilter = prevNF
    })
  }

  it('derives attributeFilter including core and custom selector attributes and ignores style/animation mutations', async () => {
    const customAdapter: SiteAdapter = {
      ...genericAdapter,
      attachmentPreviewSelectors: [...genericAdapter.attachmentPreviewSelectors, '[data-custom-chip="ready"]']
    }
    const filter = buildAttributeFilter(customAdapter)
    for (const required of ['title', 'aria-label', 'class', 'role', 'data-testid', 'data-test-id', 'contenteditable']) {
      assert.ok(filter.includes(required), `attributeFilter missing ${required}`)
    }
    assert.ok(filter.includes('data-custom-chip'))
    assert.equal(filter.includes('style'), false)
    assert.equal(filter.includes('transform'), false)

    const doc = new MiniDocument()
    const spinner = doc.createElement('svg')
    doc.body.appendChild(spinner, true)

    await withMiniDom(doc, async () => {
      const watcher = waitForAttachmentConfirmation(
        doc.body as unknown as HTMLElement,
        chatgptAdapter,
        'report.pdf',
        null,
        150
      )
      assert.ok(Array.isArray(doc.lastObserveOptions?.attributeFilter))
      assert.equal(doc.lastObserveOptions?.attributeFilter?.includes('style'), false)

      for (let i = 0; i < 50; i++) {
        spinner.setAttribute('style', `transform: rotate(${i * 7}deg)`)
        spinner.setAttribute('transform', `rotate(${i * 7})`)
        spinner.setAttribute('d', `M0 ${i} L10 ${i}`)
      }
      await new Promise((r) => setTimeout(r, 20))
      assert.equal(doc.observerCallbacks, 0, 'unrelated style/SVG animation mutations must trigger zero callbacks')
      watcher.cancel()
      assert.equal(await watcher.promise, false)
    })
  })

  it('confirms incrementally for childList, characterData, and filtered attributes while respecting exclusions', async () => {
    const doc = new MiniDocument()
    const editor = doc.createElement('div')
    editor.setAttribute('contenteditable', 'true', true)
    const overlay = doc.createElement('div')
    overlay.setAttribute('id', OVERLAY_HOST_ID, true)
    const chatContainer = doc.createElement('div')
    doc.body.appendChild(editor, true)
    doc.body.appendChild(overlay, true)
    doc.body.appendChild(chatContainer, true)

    await withMiniDom(doc, async () => {
      // 1. Exclusions: overlay and editor (when allowAttachmentSignalsInsideEditor is false) must never confirm
      const wExcluded = waitForAttachmentConfirmation(
        doc.body as unknown as HTMLElement,
        chatgptAdapter,
        'spec.pdf',
        editor as unknown as HTMLElement,
        80
      )
      const overlayChip = doc.createElement('div')
      overlayChip.setAttribute('data-testid', 'attachment-item', true)
      overlayChip.appendChild(doc.createTextNode('spec.pdf'), true)
      overlay.appendChild(overlayChip)

      const editorChip = doc.createElement('div')
      editorChip.setAttribute('data-testid', 'attachment-item', true)
      editorChip.appendChild(doc.createTextNode('spec.pdf'), true)
      editor.appendChild(editorChip)

      assert.equal(await wExcluded.promise, false, 'excluded overlay/editor mutations must not confirm')

      // 2. childList confirmation on non-excluded node
      const wChild = waitForAttachmentConfirmation(
        doc.body as unknown as HTMLElement,
        chatgptAdapter,
        'budget.xlsx',
        editor as unknown as HTMLElement,
        500
      )
      const treeWalksBeforeChild = doc.treeWalkerCalls
      const preview = doc.createElement('div')
      preview.setAttribute('data-testid', 'file-thumbnail', true)
      chatContainer.appendChild(preview)
      assert.equal(await wChild.promise, true)
      assert.equal(
        doc.treeWalkerCalls,
        treeWalksBeforeChild,
        'childList confirmation should not trigger full TreeWalker'
      )

      // 3. characterData confirmation on streaming text node
      const streamEl = doc.createElement('span')
      const streamText = doc.createTextNode('Uploading ')
      streamEl.appendChild(streamText, true)
      chatContainer.appendChild(streamEl, true)

      const wChar = waitForAttachmentConfirmation(
        doc.body as unknown as HTMLElement,
        chatgptAdapter,
        'architecture-diagram.png',
        editor as unknown as HTMLElement,
        500
      )
      const treeWalksBeforeChar = doc.treeWalkerCalls
      streamText.nodeValue = 'Uploaded architecture-diagram.png'
      assert.equal(await wChar.promise, true)
      assert.equal(
        doc.treeWalkerCalls,
        treeWalksBeforeChar,
        'characterData confirmation should not trigger full TreeWalker'
      )

      // 4. Filtered attribute confirmation (title / aria-label / role / class)
      const chipEl = doc.createElement('div')
      chatContainer.appendChild(chipEl, true)
      const wAttr = waitForAttachmentConfirmation(
        doc.body as unknown as HTMLElement,
        chatgptAdapter,
        'invoice-2026.pdf',
        editor as unknown as HTMLElement,
        500
      )
      const treeWalksBeforeAttr = doc.treeWalkerCalls
      chipEl.setAttribute('aria-label', 'Attached invoice-2026.pdf')
      assert.equal(await wAttr.promise, true)
      assert.equal(
        doc.treeWalkerCalls,
        treeWalksBeforeAttr,
        'attribute confirmation should not trigger full TreeWalker'
      )

      // 5. WorkBuddy allowAttachmentSignalsInsideEditor = true: child chip inside editor confirms, direct text does not
      const wbEditor = doc.createElement('div')
      wbEditor.setAttribute('class', 'cr-input-editor-host', true)
      wbEditor.setAttribute('contenteditable', 'true', true)
      doc.body.appendChild(wbEditor, true)

      const wWbDirectText = waitForAttachmentConfirmation(
        doc.body as unknown as HTMLElement,
        workbuddyCnAdapter,
        'direct-paste.txt',
        wbEditor as unknown as HTMLElement,
        60
      )
      wbEditor.appendChild(doc.createTextNode('direct-paste.txt'))
      assert.equal(await wWbDirectText.promise, false, 'direct text node inside editor remains excluded')

      const wWbInlineChip = waitForAttachmentConfirmation(
        doc.body as unknown as HTMLElement,
        workbuddyCnAdapter,
        'inline-file.txt',
        wbEditor as unknown as HTMLElement,
        500
      )
      const inlineChip = doc.createElement('span')
      inlineChip.setAttribute('class', 'fileTag', true)
      inlineChip.setAttribute('contenteditable', 'false', true)
      inlineChip.appendChild(doc.createTextNode('inline-file.txt'), true)
      wbEditor.appendChild(inlineChip)
      assert.equal(await wWbInlineChip.promise, true, 'inline attachment chip inside WorkBuddy editor must confirm')
    })
  })

  it('does not falsely confirm on baseline attribute churn and avoids full-scope walks on high-frequency unrelated mutations', async () => {
    const doc = new MiniDocument()
    const editor = doc.createElement('div')
    const overlay = doc.createElement('div')
    overlay.setAttribute('id', OVERLAY_HOST_ID, true)
    for (let i = 0; i < 40; i++) {
      const overlayItem = doc.createElement('p')
      overlayItem.appendChild(doc.createTextNode(`overlay line ${i}`), true)
      overlay.appendChild(overlayItem, true)
    }
    doc.body.appendChild(editor, true)
    doc.body.appendChild(overlay, true)

    // Pre-existing baseline spinner + 300 chat messages
    const existingSpinner = doc.createElement('svg')
    existingSpinner.setAttribute('class', 'animate-spin', true)
    doc.body.appendChild(existingSpinner, true)

    const chatFeed = doc.createElement('div')
    const streamNodes: MiniText[] = []
    for (let i = 0; i < 300; i++) {
      const msg = doc.createElement('div')
      msg.setAttribute('class', 'chat-msg', true)
      const txt = doc.createTextNode(`Message #${i}: normal chat content without target`)
      msg.appendChild(txt, true)
      chatFeed.appendChild(msg, true)
      if (i < 20) streamNodes.push(txt)
    }
    doc.body.appendChild(chatFeed, true)

    await withMiniDom(doc, async () => {
      const watcher = waitForAttachmentConfirmation(
        doc.body as unknown as HTMLElement,
        chatgptAdapter,
        'release-notes.md',
        editor as unknown as HTMLElement,
        100
      )
      // Baseline scan runs exactly 1 TreeWalker and skips overlay subtree at element level
      assert.equal(doc.treeWalkerCalls, 1)
      assert.ok(
        doc.treeWalkerVisitedNodes < 660,
        `expected overlay subtree to be skipped, visited ${doc.treeWalkerVisitedNodes}`
      )

      // High-frequency unrelated mutations: baseline spinner class churn + streaming text + new chat lines
      for (let round = 0; round < 100; round++) {
        existingSpinner.setAttribute('class', `animate-spin frame-${round}`)
        streamNodes[round % streamNodes.length].nodeValue = `Streaming token ${round}`
        const line = doc.createElement('span')
        line.appendChild(doc.createTextNode(`chunk ${round}`), true)
        chatFeed.appendChild(line)
        await Promise.resolve()
      }

      // Still only 1 TreeWalker call (from baseline); zero full-scope walks during the 100 mutation batches!
      assert.equal(
        doc.treeWalkerCalls,
        1,
        'high-frequency unrelated mutations must not trigger full-scope TreeWalker scans'
      )
      assert.equal(await watcher.promise, false, 'baseline spinner churn and unrelated mutations must not confirm')
      // Final timeout check runs 1 additional TreeWalker (total 2)
      assert.equal(doc.treeWalkerCalls, 2)
    })
  })

  it('coalesces over-budget batches via trailing throttle and retains final timeoutMs fallback check', async () => {
    const doc = new MiniDocument()
    const container = doc.createElement('div')
    doc.body.appendChild(container, true)

    await withMiniDom(doc, async () => {
      // 1. Over-budget batch (> 200 nodes) coalesces into throttled fallback and confirms
      const watcher = waitForAttachmentConfirmation(
        doc.body as unknown as HTMLElement,
        genericAdapter,
        'large-batch.zip',
        null,
        500
      )
      const callsAfterBaseline = doc.treeWalkerCalls
      const nodes: MiniElement[] = []
      for (let i = 0; i < 250; i++) {
        const el = doc.createElement('div')
        el.appendChild(doc.createTextNode(`row ${i}`), true)
        nodes.push(el)
      }
      const matchEl = doc.createElement('div')
      matchEl.setAttribute('data-testid', 'attachment-card', true)
      nodes.push(matchEl)

      // Dispatch two huge batches back-to-back
      container.appendChildrenBatch(nodes.slice(0, 130))
      container.appendChildrenBatch(nodes.slice(130))

      assert.equal(await watcher.promise, true, 'throttled fallback check must confirm over-budget batch')
      // Preview selector matched via countSignals BEFORE countFileNameMentions, so TreeWalker was NOT even needed!
      assert.equal(doc.treeWalkerCalls, callsAfterBaseline)

      // 2. Unobserved DOM update still confirmed at timeoutMs
      const unobservedWatcher = waitForAttachmentConfirmation(
        doc.body as unknown as HTMLElement,
        genericAdapter,
        'silent-upload.pdf',
        null,
        50
      )
      const silentChip = doc.createElement('div')
      silentChip.appendChild(doc.createTextNode('silent-upload.pdf'), true)
      container.appendChild(silentChip, true) // silent=true: no MutationObserver notification
      assert.equal(await unobservedWatcher.promise, true, 'final timeoutMs check must catch unobserved changes')
    })
  })
})

describe('Background IndexedDB Multipart Reassembly & Unified Sidepanel', () => {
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

  it('unifies sidepanel into Workbench, Local Library, and Settings tabs without duplicate controls', () => {
    const html = fs.readFileSync(path.resolve(process.cwd(), 'browser-extension/src/sidepanel/index.html'), 'utf8')

    // Three top-level tabs: pack (Workbench), library (Local SQLite Reader), and settings
    const tabMatches = [...html.matchAll(/data-tab="([^"]+)"/g)].map((m) => m[1])
    assert.deepEqual(tabMatches, ['pack', 'library', 'settings'])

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
  })
})

describe('Cross-Language Heuristic Token Estimation', () => {
  it('matches shared ASCII, code, CJK, binary, and formatting vectors in protocol/vectors/token-vectors.json', () => {
    const raw = fs.readFileSync(path.resolve(process.cwd(), 'protocol/vectors/token-vectors.json'), 'utf8')
    const vectors = JSON.parse(raw) as {
      estimate: Array<{ name: string; text: string; isBinary: boolean; isMedia: boolean; expected: number }>
      format: Array<{ tokens: number; expected: string }>
    }

    for (const tc of vectors.estimate) {
      const actual = estimateEntryTokens(tc.text, tc.isBinary, tc.isMedia)
      assert.equal(actual, tc.expected, `estimateEntryTokens mismatch for vector "${tc.name}"`)
      if (!tc.isBinary && !tc.isMedia) {
        assert.equal(estimateTokens(tc.text), tc.expected, `estimateTokens mismatch for vector "${tc.name}"`)
      }
    }

    for (const fc of vectors.format) {
      assert.equal(formatTokens(fc.tokens), fc.expected, `formatTokens mismatch for ${fc.tokens}`)
    }
  })
})

describe('Protocol fileNaming & Rust sanitize_suggested_filename parity', () => {
  it('sanitizes illegal characters, collapses whitespace, trims leading/trailing dots, and caps at 80 code points', () => {
    assert.equal(sanitizeBaseName('  ...hello:world/test?*.txt...  '), 'hello_world_test__.txt')
    assert.equal(sanitizeBaseName('https://example.com/?a=1&b=2'), 'https___example.com__a=1&b=2')
    assert.equal(sanitizeBaseName('foo\t\n   bar'), 'foo__ bar')
    assert.equal(sanitizeBaseName('foo    bar'), 'foo bar')
    assert.equal(sanitizeBaseName('___...   '), '')

    const longEmoji = '😀'.repeat(90)
    const sanitizedLong = sanitizeBaseName(longEmoji)
    assert.equal(Array.from(sanitizedLong).length, 80)
  })

  it('recognizes common code/text extensions consistently with PURE_EXT_RE while excluding URL/domain TLDs in hasRealExtension', () => {
    const commonExtensions = [
      'txt',
      'md',
      'markdown',
      'json',
      'log',
      'yaml',
      'yml',
      'toml',
      'xml',
      'csv',
      'html',
      'htm',
      'css',
      'scss',
      'js',
      'jsx',
      'ts',
      'tsx',
      'vue',
      'svelte',
      'rs',
      'py',
      'go',
      'java',
      'kt',
      'sh',
      'ps1',
      'sql',
      'ini',
      'conf',
      'c',
      'h',
      'cc',
      'cpp',
      'hpp',
      'cs',
      'swift',
      'php',
      'rb',
      'pl',
      'lua',
      'dart',
      'zig',
      'graphql'
    ]
    for (const ext of commonExtensions) {
      assert.equal(hasRealExtension(`sample.${ext}`), true, `expected .${ext} to be recognized`)
      assert.equal(
        hasRealExtension(`SAMPLE.${ext.toUpperCase()}`),
        true,
        `expected .${ext.toUpperCase()} to be recognized`
      )
    }

    // URL/domain TLDs, numeric-only suffixes, overly long suffixes, dotfiles, and trailing dots must NOT match
    assert.ok(NON_FILE_EXTENSION_TLDS.has('com'))
    assert.ok(NON_FILE_EXTENSION_TLDS.has('io'))
    assert.ok(NON_FILE_EXTENSION_TLDS.has('dev'))
    assert.ok(NON_FILE_EXTENSION_TLDS.has('org'))
    for (const nonExt of [
      'https___example.com',
      'https___example.COM',
      'docs.io',
      'service.dev',
      'portal.org',
      'site.net',
      'demo.vercel.app',
      'example.cn',
      'version.2026',
      'file.toolongext',
      '.txt',
      '.tsx',
      'trailing.',
      'noextension'
    ]) {
      assert.equal(hasRealExtension(nonExt), false, `expected "${nonExt}" not to match hasRealExtension`)
    }
  })

  it('resolves expected MIME types in getMimeType', () => {
    assert.equal(getMimeType('bundle.ZIP'), 'application/zip')
    assert.equal(getMimeType('README.md'), 'text/markdown')
    assert.equal(getMimeType('notes.markdown'), 'text/markdown')
    assert.equal(getMimeType('data.json'), 'application/json')
    assert.equal(getMimeType('table.csv'), 'text/csv')
    assert.equal(getMimeType('script.py'), 'text/x-python')
    assert.equal(getMimeType('index.html'), 'text/html')
    assert.equal(getMimeType('legacy.htm'), 'text/html')
    assert.equal(getMimeType('shot.png'), 'image/png')
    assert.equal(getMimeType('photo.jpg'), 'image/jpeg')
    assert.equal(getMimeType('photo.jpeg'), 'image/jpeg')
    assert.equal(getMimeType('hero.webp'), 'image/webp')
    assert.equal(getMimeType('anim.gif'), 'image/gif')
    assert.equal(getMimeType('icon.svg'), 'image/svg+xml')
    assert.equal(getMimeType('bitmap.bmp'), 'image/bmp')
    assert.equal(getMimeType('spec.pdf'), 'application/pdf')
    assert.equal(getMimeType('doc.docx'), 'application/vnd.openxmlformats-officedocument.wordprocessingml.document')
    assert.equal(getMimeType('sheet.xlsx'), 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet')
    assert.equal(getMimeType('deck.pptx'), 'application/vnd.openxmlformats-officedocument.presentationml.presentation')
    assert.equal(getMimeType('notes.txt'), 'text/plain')
    assert.equal(getMimeType('unknown.xyz'), 'text/plain')
  })

  it('appends default extension for URL titles while preserving recognized extensions and pure-extension overrides in makeTextFileName', () => {
    const t1 = new Date(2026, 4, 2, 11, 22, 33)
    const t2 = new Date(2026, 4, 2, 11, 22, 34)
    const t3 = new Date(2026, 4, 2, 11, 22, 35)
    const t4 = new Date(2026, 4, 2, 11, 22, 36)

    // Rust parity: URL titles ending in TLDs like .com or .io must get .txt (or chosen defaultExt) appended
    assert.equal(makeTextFileName('body', 'https://example.com', '.txt', true, t1).fileName, 'https___example.com.txt')
    assert.equal(
      makeTextFileName('body', 'https://example.com/?a=1&b=2', '.txt', true, t1).fileName,
      'https___example.com__a=1&b=2.txt'
    )
    assert.equal(makeTextFileName('body', 'cliprelay.io', '.md', true, t2).fileName, 'cliprelay.io.md')

    // Recognized text/code extensions are preserved without double extension (including common non-23-list extensions)
    assert.equal(makeTextFileName('body', 'notes.md', '.txt', true, t2).fileName, 'notes.md')
    assert.equal(makeTextFileName('body', 'config.yaml', '.txt', true, t2).fileName, 'config.yaml')
    assert.equal(makeTextFileName('body', 'main.rs', '.txt', true, t2).fileName, 'main.rs')
    assert.equal(makeTextFileName('body', 'App.tsx', '.txt', true, t2).fileName, 'App.tsx')
    assert.equal(makeTextFileName('body', 'Button.jsx', '.txt', true, t2).fileName, 'Button.jsx')
    assert.equal(makeTextFileName('body', 'View.vue', '.txt', true, t2).fileName, 'View.vue')
    assert.equal(makeTextFileName('body', 'main.cpp', '.txt', true, t2).fileName, 'main.cpp')
    assert.equal(makeTextFileName('body', 'README.markdown', '.txt', true, t2).fileName, 'README.markdown')
    assert.equal(makeTextFileName('body', 'script.ps1', '.txt', true, t2).fileName, 'script.ps1')
    assert.equal(makeTextFileName('body', 'App.swift', '.txt', true, t2).fileName, 'App.swift')
    assert.equal(makeTextFileName('body', 'index.php', '.txt', true, t2).fileName, 'index.php')

    // Pure-extension custom names override defaultExt and stay consistent with hasRealExtension
    const pureExtSmart = makeTextFileName('# Release Notes\nbody', '.md', '.txt', true, t3)
    assert.equal(pureExtSmart.fileName, 'Release_Note_112235.md')

    const pureTsx = makeTextFileName('export default function App() {}', '.tsx', '.txt', false, t3)
    assert.equal(pureTsx.fileName, 'paste_20260502_112235_2.tsx')

    const pureExtNoSmart = makeTextFileName('body', '  .PY  ', '.txt', false, t4)
    assert.equal(pureExtNoSmart.fileName, 'paste_20260502_112236.py')

    // Same-second sequence increments deterministically
    const sameSec = makeTextFileName('body', '', '.txt', false, t4)
    assert.equal(sameSec.fileName, 'paste_20260502_112236_2.txt')
  })
})
