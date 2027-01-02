import * as assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import { buildRestoreAttachments } from '../browser-extension/src/shared/archiveRestore'
import { DEFAULT_SETTINGS, sanitizeSettings } from '../browser-extension/src/shared/settings'
import { estimateBlockClipForChat, parseBlockClipText } from '../protocol/ts/blockclipParser'
import { getMimeType } from '../protocol/ts/fileNaming'
import {
  BUILTIN_PROMPT_TEMPLATES,
  renderPromptTemplate,
  resolvePromptTemplate,
  resolveTemplateInstruction,
  sanitizeCustomTemplates
} from '../protocol/ts/promptTemplates'
import {
  buildSingleXmlText,
  escapeXmlAttr,
  escapeXmlText,
  formatXmlFileElement,
  wrapXmlCdata
} from '../protocol/ts/xmlPacker'
import type { ExtractedZipFile } from '../protocol/ts/zipReader'

const encoder = new TextEncoder()
const decoder = new TextDecoder()

function makeTextFile(relativePath: string, content: string, language = 'typescript'): ExtractedZipFile {
  return {
    relativePath,
    bytes: encoder.encode(content),
    isBinary: false,
    isMedia: false,
    isSensitive: false,
    mimeType: 'text/plain',
    language,
    textContent: content
  }
}

function makeMediaFile(relativePath: string, byteLen: number, mimeType = 'image/png'): ExtractedZipFile {
  const bytes = new Uint8Array(byteLen)
  bytes.fill(0xab)
  return {
    relativePath,
    bytes,
    isBinary: true,
    isMedia: true,
    isSensitive: false,
    mimeType,
    language: 'plaintext'
  }
}

/**
 * Lightweight structural well-formedness check for generated XML documents:
 * verifies XML prolog, balanced non-CDATA tags, and no unescaped `]]>` inside CDATA.
 */
function assertWellFormedClipRelayXml(xml: string): void {
  assert.ok(xml.startsWith('<?xml version="1.0" encoding="UTF-8"?>\n'), 'XML should start with UTF-8 XML declaration')
  // Strip CDATA sections while asserting none contain raw `]]>` (which would terminate early)
  let stripped = ''
  let pos = 0
  while (pos < xml.length) {
    const start = xml.indexOf('<![CDATA[', pos)
    if (start === -1) {
      stripped += xml.slice(pos)
      break
    }
    stripped += xml.slice(pos, start)
    const end = xml.indexOf(']]>', start + 9)
    assert.ok(end !== -1, 'Every <![CDATA[ must have a matching ]]>')
    pos = end + 3
  }
  assert.equal(stripped.includes(']]>'), false, 'No stray ]]> should appear outside CDATA sections')

  // Verify tag stack balance outside CDATA
  const tagStack: string[] = []
  const tagRe = /<(\/?)([A-Za-z_][\w:-]*)(?:\s[^<>]*?)?(\/?)>/g
  let match: RegExpExecArray | null = tagRe.exec(stripped)
  while (match !== null) {
    const [, isClose, tagName, isSelfClosing] = match
    if (isClose) {
      const top = tagStack.pop()
      assert.equal(top, tagName, `Mismatched closing tag </${tagName}> (expected </${top}>)`)
    } else if (!isSelfClosing) {
      tagStack.push(tagName)
    }
    match = tagRe.exec(stripped)
  }
  assert.deepEqual(tagStack, [], `Unclosed XML tags: ${tagStack.join(', ')}`)
}

describe('protocol/ts XML serializer (xmlPacker)', () => {
  it('escapes XML attributes, text, and strips XML-illegal control characters', () => {
    assert.equal(escapeXmlAttr(`a&b<c>"d"'e'`), 'a&amp;b&lt;c&gt;&quot;d&quot;&apos;e&apos;')
    assert.equal(escapeXmlText('1 < 2 & 3 > 0'), '1 &lt; 2 &amp; 3 &gt; 0')
    assert.equal(escapeXmlText('ok\t\n\r\x00\x07\x1Fend'), 'ok\t\n\rend')
  })

  it('safely splits ]]> sequences inside CDATA blocks and normalizes CRLF', () => {
    const tricky = 'const end = "]]>";\r\nconst nested = "]]]]><![CDATA[>";\rconst xml = "<tag>&</tag>";'
    const cdata = wrapXmlCdata(tricky)
    assert.ok(cdata.startsWith('<![CDATA[\n'))
    assert.ok(cdata.endsWith('\n]]>'))
    assert.ok(cdata.includes(']]]]><![CDATA[>'))

    const doc = buildSingleXmlText([{ relativePath: 'src/a&b.ts', content: tricky }])
    assertWellFormedClipRelayXml(doc)
    assert.ok(doc.includes('path="src/a&amp;b.ts"'))
  })

  it('emits Repomix-compatible <file_summary>, <directory_structure>, <files>, and optional <instruction>', () => {
    const xml = buildSingleXmlText(
      [
        { relativePath: 'src/index.ts', content: 'export const x = 1\n' },
        { relativePath: 'assets/logo.png', content: '', isBinary: true }
      ],
      { instruction: 'Review <all> & verify' }
    )
    assertWellFormedClipRelayXml(xml)
    assert.ok(xml.includes('<instruction>\nReview &lt;all&gt; &amp; verify\n</instruction>'))
    assert.ok(xml.includes('<file_summary>'))
    assert.ok(xml.includes('<file_count>2</file_count>'))
    assert.ok(xml.includes('<directory_structure>'))
    assert.ok(xml.includes('<files>'))
    assert.ok(xml.includes('<file path="src/index.ts">'))
    assert.ok(xml.includes('<file path="assets/logo.png" binary="true">'))
  })

  it('maps .xml to application/xml in getMimeType', () => {
    assert.equal(getMimeType('bundle.xml'), 'application/xml')
  })
})

describe('protocol/ts zero-dependency prompt template renderer', () => {
  it('provides all 5 built-in presets (none, code_review, bug_fix, refactor, explain)', () => {
    const ids = BUILTIN_PROMPT_TEMPLATES.map((t) => t.id)
    assert.deepEqual(ids, ['none', 'code_review', 'bug_fix', 'refactor', 'explain'])
    assert.equal(resolvePromptTemplate('none'), null)
    assert.ok(resolvePromptTemplate('code_review')?.instructions.length)
  })

  it('substitutes placeholders in a single pass without recursive expansion or $& corruption', () => {
    const tpl = 'Count: {{file_count}}\nInstr: {{ instructions }}\nTree:\n{{directory_tree}}\nFiles:\n{{files}}'
    const rendered = renderPromptTemplate(tpl, {
      instructions: 'Check $& and {{files}}',
      directory_tree: '.\n└── a.ts',
      files: 'const s = "{{instructions}} $& $1";',
      file_count: 1
    })
    assert.equal(
      rendered,
      'Count: 1\nInstr: Check $& and {{files}}\nTree:\n.\n└── a.ts\nFiles:\nconst s = "{{instructions}} $& $1";'
    )
  })

  it('leaves unknown placeholders untouched and never evaluates expressions', () => {
    const rendered = renderPromptTemplate('Hello {{process.exit(1)}} {{file_count}}', { file_count: 3 })
    assert.equal(rendered, 'Hello {{process.exit(1)}} 3')
  })

  it('sanitizes custom templates and prevents overriding built-in IDs', () => {
    const sanitized = sanitizeCustomTemplates([
      { id: 'code_review', name: 'Hijack', instructions: 'bad', template: 'bad' },
      { id: 'custom_1', name: 'Security Audit', instructions: 'Find vulns', template: 'Audit {{file_count}} files' },
      { id: 'custom_1', name: 'Duplicate', instructions: 'dup', template: 'dup' },
      { id: '', name: 'No ID', instructions: 'x', template: 'x' }
    ])
    assert.equal(sanitized.length, 1)
    assert.equal(sanitized[0].id, 'custom_1')
    const resolved = resolvePromptTemplate('custom_1', sanitized)
    assert.equal(resolveTemplateInstruction(resolved, { file_count: 4 }), 'Audit 4 files')
  })
})

describe('browser-extension settings & hybrid_xml archiveRestore', () => {
  it('keeps zip as default restoreMode and sanitizes hybrid_xml + custom templates', () => {
    assert.equal(DEFAULT_SETTINGS.restoreMode, 'zip')
    assert.equal(DEFAULT_SETTINGS.activePromptTemplateId, 'none')

    const clean = sanitizeSettings({
      restoreMode: 'hybrid_xml',
      activePromptTemplateId: 'custom_sec',
      customPromptTemplates: [
        { id: 'custom_sec', name: 'Sec', instructions: 'Check auth', template: 'Check {{file_count}} files' }
      ]
    })
    assert.equal(clean.restoreMode, 'hybrid_xml')
    assert.equal(clean.activePromptTemplateId, 'custom_sec')
    assert.equal(clean.customPromptTemplates.length, 1)

    const fallback = sanitizeSettings({
      restoreMode: 'invalid_mode',
      activePromptTemplateId: 'missing_id'
    })
    assert.equal(fallback.restoreMode, 'zip')
    assert.equal(fallback.activePromptTemplateId, 'none')
  })

  it('generates valid single .xml attachment with <instruction> and standalone companion media', async () => {
    const files: ExtractedZipFile[] = [
      makeTextFile('src/app.ts', 'export const a = "]]>"\n'),
      makeMediaFile('images/shot.png', 128, 'image/png')
    ]
    const tpl = resolvePromptTemplate('code_review')
    const out = await buildRestoreAttachments(files, 'hybrid_xml', 'demo', undefined, undefined, {
      promptTemplate: tpl
    })

    assert.equal(out.attachments.length, 2)
    assert.equal(out.attachments[0].fileName, 'demo.xml')
    assert.equal(out.attachments[0].mimeType, 'application/xml')
    assert.equal(out.attachments[1].fileName, 'shot.png')
    assert.equal(out.attachments[1].mimeType, 'image/png')

    const xml = decoder.decode(out.attachments[0].bytes)
    assertWellFormedClipRelayXml(xml)
    assert.ok(xml.includes('<instruction>'))
    assert.ok(xml.includes('<file_summary>'))
    assert.ok(xml.includes('<directory_structure>'))
    assert.ok(xml.includes('<companion_media>'))
    assert.ok(xml.includes('attachment="shot.png"'))
    assert.ok(xml.includes('<file path="src/app.ts">'))
  })

  it('splits oversized hybrid_xml output into multiple valid .xml parts strictly within maxAttachmentBytes', async () => {
    const files: ExtractedZipFile[] = [
      makeTextFile('src/alpha.ts', `${'const alpha = "hello ]]> world";\n'.repeat(60)}`),
      makeTextFile('src/beta.ts', `${'const beta = "<tag>&</tag>";\n'.repeat(60)}`),
      makeTextFile('src/huge.ts', `${'export const line = "0123456789abcdef]]>";\n'.repeat(120)}`)
    ]
    const maxBytes = 1800
    const tpl = resolvePromptTemplate('bug_fix')
    const out = await buildRestoreAttachments(files, 'hybrid_xml', 'bigrepo', undefined, undefined, {
      maxAttachmentBytes: maxBytes,
      promptTemplate: tpl
    })

    assert.ok(out.attachments.length >= 3, `Expected >= 3 split XML parts, got ${out.attachments.length}`)
    assert.equal(out.splitPartCount, out.attachments.length)

    let combinedXml = ''
    for (let i = 0; i < out.attachments.length; i++) {
      const att = out.attachments[i]
      assert.equal(att.mimeType, 'application/xml')
      assert.ok(att.fileName.includes(`_part${i + 1}of${out.attachments.length}.xml`))
      assert.ok(
        att.bytes.byteLength <= maxBytes,
        `Part ${i + 1} (${att.bytes.byteLength} B) exceeded maxAttachmentBytes (${maxBytes} B)`
      )
      const xml = decoder.decode(att.bytes)
      assertWellFormedClipRelayXml(xml)
      assert.ok(xml.includes(`part="${i + 1}" total_parts="${out.attachments.length}"`))
      assert.ok(xml.includes(`<part>${i + 1} / ${out.attachments.length}</part>`))
      combinedXml += xml
    }

    assert.ok(combinedXml.includes('<instruction>'))
    assert.ok(combinedXml.includes('<directory_structure>'))
    assert.ok(combinedXml.includes('path="src/alpha.ts"'))
    assert.ok(combinedXml.includes('path="src/beta.ts"'))
    assert.ok(combinedXml.includes('path="src/huge.ts"'))
  })

  it('keeps BlockClip Markdown parser auto-interception working without regression', () => {
    const mdSample =
      'File: src/a.ts\n\n```typescript\nexport const a = 1\n```\n\n---\n\nFile: src/b.ts\n\n```typescript\nexport const b = 2\n```\n'
    const probe = estimateBlockClipForChat(mdSample)
    assert.equal(probe.match, true)
    assert.equal(probe.estimatedFiles, 2)
    const parsed = parseBlockClipText(mdSample)
    assert.equal(parsed.length, 2)

    // Direct XML output must not accidentally trigger Markdown BlockClip parser
    const xmlSample = formatXmlFileElement({ relativePath: 'src/a.ts', content: 'export const a = 1' })
    assert.equal(estimateBlockClipForChat(xmlSample).match, false)
  })
})
