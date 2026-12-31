import * as assert from 'node:assert/strict'
import * as fs from 'node:fs'
import * as path from 'node:path'
import { describe, it } from 'node:test'
import {
  type ActiveTabBroadcastPayload,
  ActiveTabStatusCoordinator,
  classifyActiveTab,
  describeRestrictedPage
} from '../browser-extension/src/background/tabStatus'
import { shouldApplyActiveTabStatusEvent } from '../browser-extension/src/shared/messages'

describe('Active Tab Status Classification', () => {
  it('classifies all 8 recognized AI chat hosts as ready with siteId and displayName', () => {
    const cases: Array<{ url: string; siteId: string; displayName: string }> = [
      { url: 'https://gemini.google.com/app', siteId: 'gemini', displayName: 'Google Gemini' },
      { url: 'https://aistudio.google.com/prompts/new_chat', siteId: 'aistudio', displayName: 'Google AI Studio' },
      { url: 'https://ai.dev/prompts', siteId: 'aistudio', displayName: 'Google AI Studio' },
      { url: 'https://chatgpt.com/c/123', siteId: 'chatgpt', displayName: 'ChatGPT' },
      { url: 'https://chat.openai.com/', siteId: 'chatgpt', displayName: 'ChatGPT' },
      { url: 'https://claude.ai/new', siteId: 'claude', displayName: 'Claude' },
      { url: 'https://chat.deepseek.com/a/chat', siteId: 'deepseek', displayName: 'DeepSeek' },
      { url: 'https://www.perplexity.ai/search/test', siteId: 'perplexity', displayName: 'Perplexity' },
      { url: 'https://workbuddy.cn/chat', siteId: 'workbuddy-cn', displayName: 'WorkBuddy 国内站' },
      { url: 'https://www.workbuddy.ai/chat', siteId: 'workbuddy-ai', displayName: 'WorkBuddy 国际站' }
    ]

    for (const [idx, c] of cases.entries()) {
      const tabId = 100 + idx
      const status = classifyActiveTab({ id: tabId, url: c.url })
      assert.equal(status.state, 'ready', `Expected ready for ${c.url}`)
      assert.equal(status.siteId, c.siteId)
      assert.equal(status.tabId, tabId)
      assert.ok(status.label.includes(c.displayName), `Label "${status.label}" should include "${c.displayName}"`)
      assert.ok(status.detail.includes(c.displayName), `Detail "${status.detail}" should include "${c.displayName}"`)
    }
  })

  it('classifies generic HTTP(S) pages as warning in generic fallback mode', () => {
    for (const url of [
      'https://example.com/docs',
      'http://localhost:3000/chat',
      'https://github.com/symudo/clip-relay'
    ]) {
      const status = classifyActiveTab({ id: 42, url })
      assert.equal(status.state, 'warning', `Expected warning for ${url}`)
      assert.equal(status.siteId, 'generic')
      assert.equal(status.tabId, 42)
      assert.ok(status.label.length > 0)
      assert.ok(status.detail.length > 0)
    }
  })

  it('classifies restricted browser pages and extension stores as restricted with clear reasons', () => {
    const browserInternalUrls = [
      'chrome://extensions/',
      'chrome://settings/',
      'edge://settings/profiles',
      'about:blank',
      'about:debugging#/runtime/this-firefox',
      'chrome-extension://abcdefghijklmnop/sidepanel/index.html',
      'moz-extension://1234-5678/sidepanel/index.html',
      'devtools://devtools/bundled/inspector.html',
      'view-source:https://example.com/'
    ]

    for (const url of browserInternalUrls) {
      const reason = describeRestrictedPage(url)
      assert.ok(reason, `describeRestrictedPage should flag ${url}`)
      const status = classifyActiveTab({ id: 7, url })
      assert.equal(status.state, 'restricted', `Expected restricted for ${url}`)
      assert.equal(status.detail, reason)
      assert.equal(status.tabId, 7)
      assert.equal(status.siteId, undefined)
    }

    const storeUrls = [
      'https://chrome.google.com/webstore/detail/test/abc',
      'https://chromewebstore.google.com/detail/test/abc',
      'https://microsoftedge.microsoft.com/addons/detail/test/abc',
      'https://addons.mozilla.org/en-US/firefox/addon/test/'
    ]

    for (const url of storeUrls) {
      const reason = describeRestrictedPage(url)
      assert.ok(reason, `describeRestrictedPage should flag ${url}`)
      const status = classifyActiveTab({ id: 8, url })
      assert.equal(status.state, 'restricted', `Expected restricted for ${url}`)
      assert.equal(status.detail, reason)
      assert.ok(status.label.includes('扩展商店'))
      assert.equal(status.tabId, 8)
    }
  })

  it('classifies inaccessible tabs with missing URL or non-HTTP(S) schemes as restricted', () => {
    for (const tab of [
      { id: 10 },
      { id: 11, url: '' },
      { id: 12, url: '   ' },
      { id: 13, url: 'file:///C:/Users/demo/notes.txt' },
      { id: 14, url: 'data:text/html,<h1>Hi</h1>' },
      { id: 15, url: 'not a valid url' }
    ]) {
      const status = classifyActiveTab(tab)
      assert.equal(status.state, 'restricted', `Expected restricted for ${JSON.stringify(tab)}`)
      assert.equal(status.tabId, tab.id)
      assert.ok(status.detail.length > 0)
    }
  })

  it('classifies missing active tab as idle', () => {
    for (const tab of [null, undefined, {}]) {
      const status = classifyActiveTab(tab)
      assert.equal(status.state, 'idle')
      assert.equal(status.tabId, undefined)
      assert.equal(status.siteId, undefined)
      assert.ok(status.label.length > 0)
      assert.ok(status.detail.length > 0)
    }
  })

  it('falls back to pendingUrl during initial navigation to avoid flashing restricted state', () => {
    const emptyUrlAi = classifyActiveTab({
      id: 21,
      windowId: 3,
      url: '',
      pendingUrl: 'https://chatgpt.com/c/new'
    })
    assert.equal(emptyUrlAi.state, 'ready')
    assert.equal(emptyUrlAi.siteId, 'chatgpt')
    assert.equal(emptyUrlAi.windowId, 3)

    const undefinedUrlGeneric = classifyActiveTab({
      id: 22,
      windowId: 3,
      pendingUrl: 'https://example.com/docs'
    })
    assert.equal(undefinedUrlGeneric.state, 'warning')
    assert.equal(undefinedUrlGeneric.siteId, 'generic')
    assert.equal(undefinedUrlGeneric.windowId, 3)

    const aboutBlankWithPendingAi = classifyActiveTab({
      id: 23,
      windowId: 3,
      url: 'about:blank',
      pendingUrl: 'https://claude.ai/new'
    })
    assert.equal(aboutBlankWithPendingAi.state, 'ready')
    assert.equal(aboutBlankWithPendingAi.siteId, 'claude')

    const emptyUrlPendingRestricted = classifyActiveTab({
      id: 24,
      url: '',
      pendingUrl: 'chrome://settings/'
    })
    assert.equal(emptyUrlPendingRestricted.state, 'restricted')

    const activeUrlTakesPrecedence = classifyActiveTab({
      id: 25,
      url: 'https://gemini.google.com/app',
      pendingUrl: 'https://example.com/'
    })
    assert.equal(activeUrlTakesPrecedence.state, 'ready')
    assert.equal(activeUrlTakesPrecedence.siteId, 'gemini')
  })
})

describe('Multi-window Isolation & Monotonic Sequence Coordination', () => {
  it('filters sp:activeTabChanged events by sidepanel windowId', () => {
    assert.equal(shouldApplyActiveTabStatusEvent(1, 1), true)
    assert.equal(shouldApplyActiveTabStatusEvent(2, 1), false)
    assert.equal(shouldApplyActiveTabStatusEvent(undefined, 1), true)
    assert.equal(shouldApplyActiveTabStatusEvent(2, undefined), true)
    assert.equal(shouldApplyActiveTabStatusEvent(undefined, undefined), true)
  })

  it('discards stale async onActivated results superseded by synchronous onUpdated in the same window', async () => {
    const broadcasts: ActiveTabBroadcastPayload[] = []
    const coordinator = new ActiveTabStatusCoordinator((payload) => broadcasts.push(payload))

    let resolveSlowActivated!: (tab: { id: number; windowId: number; url: string }) => void
    const slowActivatedPromise = coordinator.publishAsync(
      1,
      () =>
        new Promise((resolve) => {
          resolveSlowActivated = resolve
        })
    )

    // Synchronous tabs.onUpdated arrives before async tabs.onActivated resolves
    const syncCommitted = coordinator.publishSync({ id: 102, windowId: 1, url: 'https://claude.ai/new' }, 1)
    assert.equal(syncCommitted, true)
    assert.equal(broadcasts.length, 1)
    assert.equal(broadcasts[0].windowId, 1)
    assert.equal(broadcasts[0].status.siteId, 'claude')

    // Stale async onActivated resolves late -> must be discarded
    resolveSlowActivated({ id: 101, windowId: 1, url: 'chrome://settings/' })
    const asyncCommitted = await slowActivatedPromise
    assert.equal(asyncCommitted, false)
    assert.equal(broadcasts.length, 1)
  })

  it('discards older async activation when rapid tab switches complete out of order', async () => {
    const broadcasts: ActiveTabBroadcastPayload[] = []
    const coordinator = new ActiveTabStatusCoordinator((payload) => broadcasts.push(payload))

    let resolveFirst!: (tab: { id: number; windowId: number; url: string }) => void
    let resolveSecond!: (tab: { id: number; windowId: number; url: string }) => void

    const first = coordinator.publishAsync(
      10,
      () =>
        new Promise((resolve) => {
          resolveFirst = resolve
        })
    )
    const second = coordinator.publishAsync(
      10,
      () =>
        new Promise((resolve) => {
          resolveSecond = resolve
        })
    )

    resolveSecond({ id: 202, windowId: 10, url: 'https://chatgpt.com/' })
    assert.equal(await second, true)

    resolveFirst({ id: 201, windowId: 10, url: 'https://example.com/' })
    assert.equal(await first, false)

    assert.equal(broadcasts.length, 1)
    assert.equal(broadcasts[0].windowId, 10)
    assert.equal(broadcasts[0].status.siteId, 'chatgpt')
  })

  it('isolates sequence tracking across windows so background window updates do not cancel foreground window updates', async () => {
    const broadcasts: ActiveTabBroadcastPayload[] = []
    const coordinator = new ActiveTabStatusCoordinator((payload) => broadcasts.push(payload))

    let resolveWindow1!: (tab: { id: number; windowId: number; url: string }) => void
    const win1Update = coordinator.publishAsync(
      1,
      () =>
        new Promise((resolve) => {
          resolveWindow1 = resolve
        })
    )

    // Window 2 updates synchronously while Window 1 async lookup is still in flight
    assert.equal(coordinator.publishSync({ id: 301, windowId: 2, url: 'chrome://extensions/' }, 2), true)

    // Window 1 resolves and must still broadcast with windowId: 1
    resolveWindow1({ id: 302, windowId: 1, url: 'https://gemini.google.com/app' })
    assert.equal(await win1Update, true)

    assert.equal(broadcasts.length, 2)
    assert.equal(broadcasts[0].windowId, 2)
    assert.equal(broadcasts[0].status.state, 'restricted')
    assert.equal(broadcasts[1].windowId, 1)
    assert.equal(broadcasts[1].status.siteId, 'gemini')

    coordinator.clearWindow(2)
  })
})

describe('Sidepanel Status Pill Markup & Styles', () => {
  it('defaults #site-status to idle with #site-status-text span', () => {
    const html = fs.readFileSync(path.resolve(process.cwd(), 'browser-extension/src/sidepanel/index.html'), 'utf8')
    assert.match(html, /id="site-status"[^>]*data-state="idle"/)
    assert.ok(html.includes('id="site-status-text"'))
  })

  it('styles warning with --tint-amber-fg and restricted with --danger on pill and dot', () => {
    const css = fs.readFileSync(path.resolve(process.cwd(), 'browser-extension/src/sidepanel/styles.css'), 'utf8')
    assert.match(css, /\.status-pill\[data-state="warning"\]\s*\{[^}]*color:\s*var\(--tint-amber-fg\)/)
    assert.match(
      css,
      /\.status-pill\[data-state="warning"\]\s+\.status-dot\s*\{[^}]*background:\s*var\(--tint-amber-fg\)/
    )
    assert.match(css, /\.status-pill\[data-state="restricted"\]\s*\{[^}]*color:\s*var\(--danger\)/)
    assert.match(css, /\.status-pill\[data-state="restricted"\]\s+\.status-dot\s*\{[^}]*background:\s*var\(--danger\)/)
  })
})
