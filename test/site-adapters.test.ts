import * as assert from 'node:assert/strict'
import * as fs from 'node:fs'
import * as path from 'node:path'
import { describe, it } from 'node:test'
import { chatgptAdapter } from '../browser-extension/src/content/adapters/chatgpt'
import { claudeAdapter } from '../browser-extension/src/content/adapters/claude'
import { deepseekAdapter } from '../browser-extension/src/content/adapters/deepseek'
import { aiStudioAdapter, geminiAdapter } from '../browser-extension/src/content/adapters/gemini'
import { genericAdapter } from '../browser-extension/src/content/adapters/generic'
import { perplexityAdapter } from '../browser-extension/src/content/adapters/perplexity'
import { REGISTERED_ADAPTERS, resolveSiteAdapter } from '../browser-extension/src/content/adapters/registry'
import { workbuddyCnAdapter, workbuddyGlobalAdapter } from '../browser-extension/src/content/adapters/workbuddy'

interface FakeElementOptions {
  tag: string
  id?: string
  classes?: string[]
  attrs?: Record<string, string>
  visible?: boolean
  disabled?: boolean
  readOnly?: boolean
  children?: FakeElement[]
}

class FakeElement {
  readonly tagName: string
  readonly id: string
  readonly classes: Set<string>
  readonly attrs: Map<string, string>
  readonly children: FakeElement[] = []
  parentElement: FakeElement | null = null
  isConnected = true
  disabled: boolean
  readOnly: boolean
  private readonly visible: boolean

  constructor(opts: FakeElementOptions) {
    this.tagName = opts.tag.toLowerCase()
    this.id = opts.id ?? ''
    this.classes = new Set(opts.classes ?? [])
    this.attrs = new Map(Object.entries(opts.attrs ?? {}))
    if (this.id) this.attrs.set('id', this.id)
    if (this.classes.size > 0) this.attrs.set('class', [...this.classes].join(' '))
    this.visible = opts.visible ?? true
    this.disabled = opts.disabled ?? false
    this.readOnly = opts.readOnly ?? false
    for (const child of opts.children ?? []) {
      this.append(child)
    }
  }

  append(child: FakeElement): FakeElement {
    child.parentElement = this
    this.children.push(child)
    return this
  }

  getBoundingClientRect(): DOMRect {
    const size = this.visible ? 100 : 0
    return {
      x: 0,
      y: 0,
      top: 0,
      left: 0,
      bottom: size,
      right: size,
      width: size,
      height: size,
      toJSON: () => ({})
    }
  }

  matches(selectorList: string): boolean {
    return selectorList
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean)
      .some((sel) => matchesComplexSelector(this, sel))
  }

  closest(selectorList: string): FakeElement | null {
    let cur: FakeElement | null = this
    while (cur) {
      if (cur.matches(selectorList)) return cur
      cur = cur.parentElement
    }
    return null
  }

  querySelectorAll(selectorList: string): FakeElement[] {
    const results: FakeElement[] = []
    const walk = (node: FakeElement) => {
      for (const child of node.children) {
        if (child.matches(selectorList)) results.push(child)
        walk(child)
      }
    }
    walk(this)
    return results
  }

  querySelector(selectorList: string): FakeElement | null {
    return this.querySelectorAll(selectorList)[0] ?? null
  }
}

function matchesSimpleSelector(el: FakeElement, simple: string): boolean {
  let rest = simple.trim()
  if (!rest) return false

  // Extract attribute selectors [...]
  const attrRegex = /\[([^\]]+)\]/g
  for (const match of rest.matchAll(attrRegex)) {
    const expr = match[1].trim()
    const opMatch = expr.match(/^([a-zA-Z0-9_-]+)\s*(\*=|\^=|=)\s*"([^"]*)"(?:\s+([iI]))?$/)
    if (opMatch) {
      const [, attrName, op, rawExpected, flag] = opMatch
      const actualRaw = el.attrs.get(attrName)
      if (actualRaw === undefined) return false
      const actual = flag ? actualRaw.toLowerCase() : actualRaw
      const expected = flag ? rawExpected.toLowerCase() : rawExpected
      if (op === '=' && actual !== expected) return false
      if (op === '*=' && !actual.includes(expected)) return false
      if (op === '^=' && !actual.startsWith(expected)) return false
    } else {
      if (!el.attrs.has(expr)) return false
    }
  }
  rest = rest.replace(attrRegex, '')

  // Extract #id and .class tokens and optional leading tag
  const tokens = rest.match(/(?:^[a-zA-Z0-9_-]+|[#.][a-zA-Z0-9_-]+)/g) ?? []
  for (const tok of tokens) {
    if (tok.startsWith('#')) {
      if (el.id !== tok.slice(1)) return false
    } else if (tok.startsWith('.')) {
      if (!el.classes.has(tok.slice(1))) return false
    } else {
      if (el.tagName !== tok.toLowerCase()) return false
    }
  }
  return true
}

function matchesComplexSelector(el: FakeElement, selector: string): boolean {
  const parts = selector.trim().split(/\s+/).filter(Boolean)
  if (parts.length === 0) return false
  if (!matchesSimpleSelector(el, parts[parts.length - 1])) return false
  let cur = el.parentElement
  for (let i = parts.length - 2; i >= 0; i--) {
    let found = false
    while (cur) {
      if (matchesSimpleSelector(cur, parts[i])) {
        found = true
        cur = cur.parentElement
        break
      }
      cur = cur.parentElement
    }
    if (!found) return false
  }
  return true
}

function createFakeDocument(children: FakeElement[], activeElement: FakeElement | null = null): Document {
  const body = new FakeElement({ tag: 'body', children })
  const doc = {
    body,
    activeElement,
    querySelectorAll: (sel: string) => body.querySelectorAll(sel),
    querySelector: (sel: string) => body.querySelector(sel)
  }
  return doc as unknown as Document
}

function el(tag: string, opts: Omit<FakeElementOptions, 'tag'> = {}): FakeElement {
  return new FakeElement({ tag, ...opts })
}

function hostFromMatchPattern(pattern: string): string {
  const m = pattern.match(/^\*:\/\/([^/]+)\/\*$/)
  assert.ok(m, `Unexpected match pattern format: ${pattern}`)
  return m[1].startsWith('*.') ? `sub.${m[1].slice(2)}` : m[1]
}

describe('Site Adapter Registry & Host Resolution', () => {
  it('registers all 8 dedicated site adapters with stable unique IDs ahead of generic fallback', () => {
    const ids = REGISTERED_ADAPTERS.map((a) => a.id)
    assert.deepEqual(ids, [
      'gemini',
      'aistudio',
      'chatgpt',
      'claude',
      'deepseek',
      'perplexity',
      'workbuddy-cn',
      'workbuddy-ai'
    ])
    assert.equal(new Set(ids).size, REGISTERED_ADAPTERS.length)
    assert.ok(!ids.includes('generic'))

    for (const adapter of REGISTERED_ADAPTERS) {
      assert.ok(adapter.displayName.length > 0, `${adapter.id} must have displayName`)
      assert.ok(adapter.defaultOrder.length > 0, `${adapter.id} must define defaultOrder`)
      assert.ok(adapter.attachmentPreviewSelectors.length > 0, `${adapter.id} must define attachmentPreviewSelectors`)
      assert.ok(adapter.progressSelectors.length > 0, `${adapter.id} must define progressSelectors`)
    }
  })

  it('resolves exact hosts, subdomains, and case-insensitive hostnames to dedicated adapters', () => {
    const cases: Array<[string, string]> = [
      ['gemini.google.com', 'gemini'],
      ['aistudio.google.com', 'aistudio'],
      ['ai.dev', 'aistudio'],
      ['chatgpt.com', 'chatgpt'],
      ['chat.openai.com', 'chatgpt'],
      ['claude.ai', 'claude'],
      ['CLAUDE.AI', 'claude'],
      ['app.claude.ai', 'claude'],
      ['chat.deepseek.com', 'deepseek'],
      ['CHAT.DEEPSEEK.COM', 'deepseek'],
      ['perplexity.ai', 'perplexity'],
      ['www.perplexity.ai', 'perplexity'],
      ['labs.perplexity.ai', 'perplexity'],
      ['workbuddy.cn', 'workbuddy-cn'],
      ['www.workbuddy.cn', 'workbuddy-cn'],
      ['workbuddy.ai', 'workbuddy-ai'],
      ['www.workbuddy.ai', 'workbuddy-ai']
    ]

    for (const [host, expectedId] of cases) {
      assert.equal(resolveSiteAdapter(host).id, expectedId, `Expected ${host} -> ${expectedId}`)
    }
  })

  it('falls back to genericAdapter for unsupported or spoofed hostnames', () => {
    const fallbackHosts = [
      '',
      'example.com',
      'deepseek.com',
      'evilclaude.ai',
      'notperplexity.ai',
      'fakechat.deepseek.com'
    ]
    for (const host of fallbackHosts) {
      assert.equal(resolveSiteAdapter(host), genericAdapter, `Expected ${host || '<empty>'} -> genericAdapter`)
    }
  })
})

describe('Manifest-to-Registry Coverage & Parity', () => {
  const chromeManifest = JSON.parse(
    fs.readFileSync(path.resolve(process.cwd(), 'browser-extension/manifests/manifest.chrome.json'), 'utf8')
  )
  const firefoxManifest = JSON.parse(
    fs.readFileSync(path.resolve(process.cwd(), 'browser-extension/manifests/manifest.firefox.json'), 'utf8')
  )

  it('keeps Chrome and Firefox content_scripts matches identical and aligned with all 8 adapters', () => {
    const chromeMatches: string[] = chromeManifest.content_scripts[0].matches
    const firefoxMatches: string[] = firefoxManifest.content_scripts[0].matches
    assert.deepEqual(chromeMatches, firefoxMatches)

    for (const required of [
      '*://claude.ai/*',
      '*://chat.deepseek.com/*',
      '*://perplexity.ai/*',
      '*://www.perplexity.ai/*'
    ]) {
      assert.ok(chromeMatches.includes(required), `Missing match pattern ${required}`)
    }

    const coveredAdapterIds = new Set<string>()
    for (const pattern of chromeMatches) {
      const sampleHost = hostFromMatchPattern(pattern)
      const adapter = resolveSiteAdapter(sampleHost)
      assert.notEqual(adapter.id, 'generic', `Manifest pattern ${pattern} resolved to genericAdapter`)
      coveredAdapterIds.add(adapter.id)
    }

    for (const adapter of REGISTERED_ADAPTERS) {
      assert.ok(
        coveredAdapterIds.has(adapter.id),
        `Registered adapter "${adapter.id}" has no matching entry in manifest content_scripts`
      )
    }
  })

  it('lists Claude, DeepSeek, and Perplexity in both manifest descriptions with expected permissions', () => {
    for (const manifest of [chromeManifest, firefoxManifest]) {
      for (const name of ['Gemini', 'AI Studio', 'ChatGPT', 'Claude', 'DeepSeek', 'Perplexity', 'WorkBuddy']) {
        assert.ok(manifest.description.includes(name), `Manifest description missing "${name}"`)
      }
    }
    assert.deepEqual(chromeManifest.permissions, [
      'clipboardRead',
      'clipboardWrite',
      'storage',
      'activeTab',
      'contextMenus',
      'sidePanel',
      'scripting',
      'nativeMessaging'
    ])
    assert.deepEqual(firefoxManifest.permissions, [
      'clipboardRead',
      'clipboardWrite',
      'storage',
      'activeTab',
      'contextMenus',
      'scripting',
      'nativeMessaging'
    ])
  })
})

describe('Adapter Selector Resolution & Exclusion Guardrails', () => {
  it('resolves Claude composer and excludes modal dialogs, search inputs, and conversation history', () => {
    const dialogEditor = el('div', {
      classes: ['ProseMirror'],
      attrs: { contenteditable: 'true', role: 'textbox' }
    })
    const searchEditor = el('div', {
      classes: ['ProseMirror'],
      attrs: { contenteditable: 'true', role: 'textbox' }
    })
    const historyEditor = el('div', {
      classes: ['ProseMirror'],
      attrs: { contenteditable: 'true', role: 'textbox' }
    })
    const composerEditor = el('div', {
      classes: ['ProseMirror'],
      attrs: { contenteditable: 'true', 'data-testid': 'chat-input' }
    })
    const composerFieldset = el('fieldset', { children: [composerEditor] })

    const doc = createFakeDocument(
      [
        el('div', { attrs: { 'data-testid': 'user-message' }, children: [historyEditor] }),
        composerFieldset,
        el('div', { attrs: { role: 'search' }, children: [searchEditor] }),
        el('div', { attrs: { role: 'dialog' }, children: [dialogEditor] })
      ],
      dialogEditor
    )

    const found = claudeAdapter.findEditor(doc)
    assert.equal(found, composerEditor as unknown as HTMLElement)
    assert.equal(claudeAdapter.findDropTarget(found, doc), composerFieldset as unknown as HTMLElement)
    assert.equal(claudeAdapter.findUploadScope(found, doc), composerFieldset as unknown as HTMLElement)
    assert.equal(claudeAdapter.findUploadScope(null, doc), composerFieldset as unknown as HTMLElement)
  })

  it('resolves DeepSeek composer and excludes dialogs, search inputs, and conversation history', () => {
    const historyTextarea = el('textarea', { attrs: { placeholder: 'Edit message' } })
    const searchTextarea = el('textarea', { attrs: { placeholder: 'Search chats' } })
    const modalTextarea = el('textarea', { attrs: { placeholder: 'Feedback' } })
    const composerTextarea = el('textarea', {
      id: 'chat-input',
      attrs: { placeholder: 'Message DeepSeek' }
    })
    const composerBox = el('div', {
      classes: ['ds-chat-input-wrapper'],
      children: [composerTextarea]
    })

    const doc = createFakeDocument(
      [
        el('div', { classes: ['ds-message'], children: [historyTextarea] }),
        composerBox,
        el('div', { attrs: { role: 'search' }, children: [searchTextarea] }),
        el('dialog', { children: [modalTextarea] })
      ],
      historyTextarea
    )

    const found = deepseekAdapter.findEditor(doc)
    assert.equal(found, composerTextarea as unknown as HTMLElement)
    assert.equal(deepseekAdapter.findDropTarget(found, doc), composerBox as unknown as HTMLElement)
    assert.equal(deepseekAdapter.findUploadScope(found, doc), composerBox as unknown as HTMLElement)
    assert.equal(deepseekAdapter.findUploadScope(null, doc), doc.body)
  })

  it('resolves Perplexity composer and excludes dialogs, search inputs, and thread history', () => {
    const threadEditor = el('div', { attrs: { contenteditable: 'true', role: 'textbox' } })
    const searchInput = el('textarea', { attrs: { placeholder: 'Ask anything' } })
    const dialogEditor = el('div', { attrs: { contenteditable: 'true', role: 'textbox' } })
    const composerEditor = el('div', {
      id: 'ask-input',
      attrs: { contenteditable: 'true', role: 'textbox' }
    })
    const composerContainer = el('div', {
      attrs: { 'data-testid': 'ask-input-container' },
      children: [composerEditor]
    })

    const doc = createFakeDocument(
      [
        el('div', { attrs: { 'data-testid': 'thread-message' }, children: [threadEditor] }),
        composerContainer,
        el('div', { attrs: { role: 'search' }, children: [searchInput] }),
        el('div', { attrs: { role: 'dialog' }, children: [dialogEditor] })
      ],
      searchInput
    )

    const found = perplexityAdapter.findEditor(doc)
    assert.equal(found, composerEditor as unknown as HTMLElement)
    assert.equal(perplexityAdapter.findDropTarget(found, doc), composerContainer as unknown as HTMLElement)
    assert.equal(perplexityAdapter.findUploadScope(found, doc), composerContainer as unknown as HTMLElement)
    assert.equal(perplexityAdapter.findUploadScope(null, doc), doc.body)
  })

  it('preserves selector resolution for Gemini, AI Studio, ChatGPT, and WorkBuddy adapters', () => {
    // Gemini
    const geminiEditor = el('div', { classes: ['ql-editor'], attrs: { role: 'textbox' } })
    const geminiComposer = el('div', { attrs: { 'data-testid': 'vega-composer' }, children: [geminiEditor] })
    const geminiDoc = createFakeDocument([geminiComposer])
    assert.equal(geminiAdapter.findEditor(geminiDoc), geminiEditor as unknown as HTMLElement)
    assert.equal(
      geminiAdapter.findUploadScope(geminiEditor as unknown as HTMLElement, geminiDoc),
      geminiComposer as unknown as HTMLElement
    )

    // AI Studio (must exclude ms-system-instructions)
    const sysPrompt = el('textarea')
    const aiStudioEditor = el('textarea', { attrs: { 'aria-label': 'Enter a prompt' } })
    const aiStudioBox = el('ms-prompt-box', { children: [aiStudioEditor] })
    const aiStudioDoc = createFakeDocument([el('ms-system-instructions', { children: [sysPrompt] }), aiStudioBox])
    assert.equal(aiStudioAdapter.findEditor(aiStudioDoc), aiStudioEditor as unknown as HTMLElement)

    // ChatGPT (must exclude conversation-turn-*)
    const turnEditor = el('div', { classes: ['ProseMirror'], attrs: { contenteditable: 'true' } })
    const chatgptEditor = el('div', {
      id: 'prompt-textarea',
      classes: ['ProseMirror'],
      attrs: { contenteditable: 'true' }
    })
    const chatgptForm = el('form', { attrs: { 'data-type': 'unified-composer' }, children: [chatgptEditor] })
    const chatgptDoc = createFakeDocument([
      el('div', { attrs: { 'data-testid': 'conversation-turn-1' }, children: [turnEditor] }),
      chatgptForm
    ])
    assert.equal(chatgptAdapter.findEditor(chatgptDoc), chatgptEditor as unknown as HTMLElement)
    assert.equal(
      chatgptAdapter.findUploadScope(chatgptEditor as unknown as HTMLElement, chatgptDoc),
      chatgptForm as unknown as HTMLElement
    )

    // WorkBuddy CN & Global
    const wbEditor = el('div', { attrs: { contenteditable: 'true', role: 'textbox' } })
    const wbBox = el('div', { classes: ['cr-input-box'], children: [wbEditor] })
    const wbDoc = createFakeDocument([wbBox])
    assert.equal(workbuddyCnAdapter.findEditor(wbDoc), wbEditor as unknown as HTMLElement)
    assert.equal(workbuddyGlobalAdapter.findEditor(wbDoc), wbEditor as unknown as HTMLElement)
    assert.equal(
      workbuddyCnAdapter.findUploadScope(wbEditor as unknown as HTMLElement, wbDoc),
      wbBox as unknown as HTMLElement
    )
  })
})
