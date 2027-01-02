import * as assert from 'node:assert/strict'
import { afterEach, describe, it } from 'node:test'
import {
  handleBgRequest,
  isContentScriptSender,
  isPrivilegedExtensionSender,
  isSameExtensionSender,
  type RuntimeSenderLike
} from '../browser-extension/src/background/index'
import type { BgRequest } from '../browser-extension/src/shared/messages'
import { DEFAULT_SETTINGS } from '../browser-extension/src/shared/settings'
import { encodeArchiveParts } from '../protocol/ts/archiveEnvelope'
import { buildZipArchive } from '../protocol/ts/zipBuilder'

const CHROME_EXT_ID = 'abcdefghijklmnopabcdefghijklmnop'
const FIREFOX_EXT_ID = 'clip-relay@symudo.github.io'
const FIREFOX_UUID = '11111111-2222-3333-4444-555555555555'

const prevBrowser = (globalThis as any).browser
const prevChrome = (globalThis as any).chrome

function resetGlobals(): void {
  if (prevBrowser === undefined) {
    delete (globalThis as any).browser
  } else {
    ;(globalThis as any).browser = prevBrowser
  }
  if (prevChrome === undefined) {
    delete (globalThis as any).chrome
  } else {
    ;(globalThis as any).chrome = prevChrome
  }
}

interface MockEnv {
  nativeConnectCalls: number
  storageSetCalls: Array<Record<string, unknown>>
  tabMessages: Array<{ tabId: number; message: any }>
  tabQueries: Array<Record<string, unknown>>
  storageStore: Record<string, unknown>
}

function installMockExtensionRuntime(namespace: 'chrome' | 'browser', runtimeId: string, baseUrl: string): MockEnv {
  delete (globalThis as any).browser
  delete (globalThis as any).chrome

  const env: MockEnv = {
    nativeConnectCalls: 0,
    storageSetCalls: [],
    tabMessages: [],
    tabQueries: [],
    storageStore: {}
  }

  const tabsById = new Map<number, { id: number; windowId: number; url: string; title: string }>([
    [42, { id: 42, windowId: 1, url: 'https://chatgpt.com/', title: 'ChatGPT' }],
    [99, { id: 99, windowId: 1, url: 'https://claude.ai/', title: 'Claude' }]
  ])

  const api: any = {
    runtime: {
      id: runtimeId,
      getURL: (rel = '') => `${baseUrl}${rel}`,
      sendMessage: (_msg: unknown, cb?: () => void) => {
        if (typeof cb === 'function') cb()
        return Promise.resolve()
      },
      connectNative: () => {
        env.nativeConnectCalls += 1
        throw new Error('connectNative should not be called in this test')
      }
    },
    storage: {
      local: {
        async get(key: string) {
          return { [key]: env.storageStore[key] }
        },
        async set(items: Record<string, unknown>) {
          env.storageSetCalls.push(items)
          Object.assign(env.storageStore, items)
        }
      }
    },
    tabs: {
      async get(tabId: number) {
        return tabsById.get(tabId) ?? null
      },
      async query(queryInfo: Record<string, unknown>) {
        env.tabQueries.push(queryInfo)
        if (queryInfo.active) {
          return [tabsById.get(99)]
        }
        return Array.from(tabsById.values())
      },
      async sendMessage(tabId: number, message: any) {
        env.tabMessages.push({ tabId, message })
        if (message?.type === 'cs:ping') {
          return { ok: true }
        }
        return {
          ok: true,
          siteId: tabId === 42 ? 'chatgpt' : 'claude',
          strategy: 'paste',
          injectedCount: Array.isArray(message?.files) ? message.files.length : 1
        }
      }
    }
  }

  if (namespace === 'browser') {
    api.sidebarAction = { toggle: () => {} }
  }

  ;(globalThis as any)[namespace] = api
  return env
}

async function makeArchivePartText(fileName = 'hello.txt', content = 'hello from cliprelay'): Promise<string> {
  const zip = await buildZipArchive([{ relativePath: fileName, content }])
  const encoded = await encodeArchiveParts(zip.bytes, { name: 'demo.zip', files: 1 })
  return encoded.parts[0]
}

async function makeMultiPartArchiveTexts(name: string): Promise<string[]> {
  // Deterministic incompressible bytes (> 64 KiB) so encodeArchiveParts produces at least 2 parts
  const payload = new Uint8Array(96 * 1024)
  let state = 0x12345678
  for (let i = 0; i < payload.length; i++) {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0
    payload[i] = state >>> 24
  }
  const zip = await buildZipArchive([{ relativePath: 'blob.bin', content: payload }])
  const encoded = await encodeArchiveParts(zip.bytes, { name, files: 1, partRawBytes: 64 * 1024 })
  assert.ok(encoded.parts.length >= 2, `expected multi-part archive for ${name}`)
  return encoded.parts
}

describe('Background sender privilege validation helpers', () => {
  it('accepts Chrome sidepanel and Firefox sidebar privileged senders', () => {
    const chromeRuntime = {
      id: CHROME_EXT_ID,
      getURL: (p: string) => `chrome-extension://${CHROME_EXT_ID}/${p}`
    }
    const chromeSidepanel: RuntimeSenderLike = {
      id: CHROME_EXT_ID,
      url: `chrome-extension://${CHROME_EXT_ID}/sidepanel/index.html`,
      origin: `chrome-extension://${CHROME_EXT_ID}`
    }
    assert.equal(isSameExtensionSender(chromeSidepanel, chromeRuntime), true)
    assert.equal(isPrivilegedExtensionSender(chromeSidepanel, chromeRuntime), true)
    assert.equal(isContentScriptSender(chromeSidepanel, chromeRuntime), false)

    const firefoxRuntime = {
      id: FIREFOX_EXT_ID,
      getURL: (p: string) => `moz-extension://${FIREFOX_UUID}/${p}`
    }
    const firefoxSidebar: RuntimeSenderLike = {
      id: FIREFOX_EXT_ID,
      url: `moz-extension://${FIREFOX_UUID}/sidepanel/index.html`
    }
    assert.equal(isSameExtensionSender(firefoxSidebar, firefoxRuntime), true)
    assert.equal(isPrivilegedExtensionSender(firefoxSidebar, firefoxRuntime), true)
    assert.equal(isContentScriptSender(firefoxSidebar, firefoxRuntime), false)
  })

  it('rejects content scripts, extension-in-tab senders, spoofed prefixes, and wrong extension IDs', () => {
    const chromeRuntime = {
      id: CHROME_EXT_ID,
      getURL: (p: string) => `chrome-extension://${CHROME_EXT_ID}/${p}`
    }

    const contentScript: RuntimeSenderLike = {
      id: CHROME_EXT_ID,
      tab: { id: 42, url: 'https://chatgpt.com/' },
      url: 'https://chatgpt.com/',
      origin: 'https://chatgpt.com'
    }
    assert.equal(isSameExtensionSender(contentScript, chromeRuntime), true)
    assert.equal(isPrivilegedExtensionSender(contentScript, chromeRuntime), false)
    assert.equal(isContentScriptSender(contentScript, chromeRuntime), true)

    const extensionPageInTab: RuntimeSenderLike = {
      id: CHROME_EXT_ID,
      tab: { id: 42, url: `chrome-extension://${CHROME_EXT_ID}/sidepanel/index.html` },
      url: `chrome-extension://${CHROME_EXT_ID}/sidepanel/index.html`
    }
    assert.equal(isPrivilegedExtensionSender(extensionPageInTab, chromeRuntime), false)

    const prefixSpoofNoTrailingSlash: RuntimeSenderLike = {
      id: CHROME_EXT_ID,
      url: `chrome-extension://${CHROME_EXT_ID}-evil/sidepanel/index.html`
    }
    assert.equal(
      isPrivilegedExtensionSender(prefixSpoofNoTrailingSlash, {
        id: CHROME_EXT_ID,
        getURL: () => `chrome-extension://${CHROME_EXT_ID}`
      }),
      false
    )

    const wrongId: RuntimeSenderLike = {
      id: 'zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz',
      url: `chrome-extension://${CHROME_EXT_ID}/sidepanel/index.html`
    }
    assert.equal(isSameExtensionSender(wrongId, chromeRuntime), false)
    assert.equal(isPrivilegedExtensionSender(wrongId, chromeRuntime), false)
    assert.equal(isContentScriptSender(wrongId, chromeRuntime), false)

    assert.equal(isSameExtensionSender(undefined, chromeRuntime), false)
    assert.equal(isSameExtensionSender({}, { id: '' }), false)
    assert.equal(isPrivilegedExtensionSender({ id: CHROME_EXT_ID }, chromeRuntime), false)
    assert.equal(isPrivilegedExtensionSender({ id: CHROME_EXT_ID, url: 'https://chatgpt.com/' }, chromeRuntime), false)
  })
})

describe('Background message dispatch sender privilege enforcement', () => {
  afterEach(async () => {
    installMockExtensionRuntime('chrome', CHROME_EXT_ID, `chrome-extension://${CHROME_EXT_ID}/`)
    await handleBgRequest(
      { type: 'bg:clearPendingArchive' },
      { id: CHROME_EXT_ID, url: `chrome-extension://${CHROME_EXT_ID}/sidepanel/index.html` }
    )
    resetGlobals()
  })

  it('blocks all 13 sidepanel-only bg:* handlers for content-script senders without side effects', async () => {
    const env = installMockExtensionRuntime('chrome', CHROME_EXT_ID, `chrome-extension://${CHROME_EXT_ID}/`)

    const contentScriptSender: RuntimeSenderLike = {
      id: CHROME_EXT_ID,
      tab: { id: 42, url: 'https://chatgpt.com/' },
      url: 'https://chatgpt.com/',
      origin: 'https://chatgpt.com'
    }

    const privilegedRequests: BgRequest[] = [
      { type: 'bg:nativeListItems', kind: 'all', query: '' },
      { type: 'bg:nativeExportItems', itemIds: ['1'], intent: 'workbench' },
      { type: 'bg:nativeStatus' },
      { type: 'bg:getExtensionId' },
      { type: 'bg:saveSettings', patch: { excludeSensitiveByDefault: false } },
      { type: 'bg:broadcastSettings', settings: DEFAULT_SETTINGS },
      {
        type: 'bg:injectFiles',
        tabId: 99,
        files: [{ fileName: 'canary.txt', mimeType: 'text/plain', dataBase64: 'Q0FOQVJZ' }]
      },
      {
        type: 'bg:injectFileChunk',
        tabId: 99,
        transferId: 'tx_1',
        fileIndex: 0,
        fileCount: 1,
        chunkIndex: 0,
        totalChunks: 1,
        fileName: 'canary.txt',
        mimeType: 'text/plain',
        dataBase64: 'Q0FOQVJZ'
      },
      { type: 'bg:injectTextAsFile', tabId: 99, text: 'canary' },
      { type: 'bg:getPendingArchive' },
      { type: 'bg:clearPendingArchive' },
      { type: 'bg:readCompletedArchiveChunk', token: 'wb_1', chunkIndex: 0 },
      { type: 'bg:getActiveTabInfo' }
    ]

    for (const req of privilegedRequests) {
      const res = await handleBgRequest(req, contentScriptSender)
      assert.equal(res.ok, false, `expected ${req.type} to be rejected for content-script sender`)
      assert.equal(res.error, 'Privileged extension origin required', `unexpected error for ${req.type}`)
      assert.ok(!res.error.includes('\n'), `error for ${req.type} must not leak stack traces`)
      assert.ok(!/[\\/]/.test(res.error), `error for ${req.type} must not leak filesystem paths`)
    }

    assert.equal(env.nativeConnectCalls, 0)
    assert.equal(env.storageSetCalls.length, 0)
    assert.equal(env.tabMessages.length, 0)
  })

  it('rejects wrong extension IDs and non-extension tabless senders for all bg:* handlers including bg:getSettings and bg:pushArchivePart', async () => {
    const env = installMockExtensionRuntime('chrome', CHROME_EXT_ID, `chrome-extension://${CHROME_EXT_ID}/`)
    const rawText = await makeArchivePartText()

    const untrustedSenders: RuntimeSenderLike[] = [
      {
        id: 'other-extension-id',
        url: `chrome-extension://${CHROME_EXT_ID}/sidepanel/index.html`
      },
      {
        id: 'other-extension-id',
        tab: { id: 42, url: 'https://chatgpt.com/' },
        url: 'https://chatgpt.com/'
      },
      {
        id: CHROME_EXT_ID,
        url: 'https://chatgpt.com/'
      },
      {
        id: CHROME_EXT_ID
      }
    ]

    for (const sender of untrustedSenders) {
      const settingsRes = await handleBgRequest({ type: 'bg:getSettings' }, sender)
      assert.equal(settingsRes.ok, false)
      assert.equal(settingsRes.error, 'Unauthorized sender')

      const archiveRes = await handleBgRequest({ type: 'bg:pushArchivePart', rawText, intent: 'quick_inject' }, sender)
      assert.equal(archiveRes.ok, false)
      assert.equal(archiveRes.error, 'Unauthorized sender')
    }

    assert.equal(env.tabMessages.length, 0)
    assert.equal(env.storageSetCalls.length, 0)
  })

  it('allows content-script senders to call bg:getSettings and forces bg:pushArchivePart to same-tab quick_inject', async () => {
    const env = installMockExtensionRuntime('chrome', CHROME_EXT_ID, `chrome-extension://${CHROME_EXT_ID}/`)
    const rawText = await makeArchivePartText('note.txt', 'safe content')

    const contentScriptSender: RuntimeSenderLike = {
      id: CHROME_EXT_ID,
      tab: { id: 42, url: 'https://chatgpt.com/' },
      url: 'https://chatgpt.com/',
      origin: 'https://chatgpt.com'
    }

    const settingsRes = await handleBgRequest({ type: 'bg:getSettings' }, contentScriptSender)
    assert.equal(settingsRes.ok, true)
    assert.equal(settingsRes.settings.excludeSensitiveByDefault, true)

    // Attempt cross-tab injection (tabId: 99) and workbench_load override from content script
    const archiveRes = await handleBgRequest(
      {
        type: 'bg:pushArchivePart',
        rawText,
        intent: 'workbench_load',
        tabId: 99,
        restoreMode: 'zip'
      },
      contentScriptSender
    )

    assert.equal(archiveRes.ok, true)
    assert.equal(archiveRes.complete, true)
    assert.equal(archiveRes.intent, 'quick_inject')
    assert.equal(archiveRes.zipBase64, undefined)
    assert.equal(archiveRes.downloadToken, undefined)
    assert.equal(archiveRes.injectResult?.ok, true)

    // Every tab message must target tab 42 (sender.tab.id), never tab 99
    assert.ok(env.tabMessages.length >= 2)
    assert.ok(env.tabMessages.every((entry) => entry.tabId === 42))
    assert.ok(env.tabMessages.some((entry) => entry.tabId === 42 && entry.message?.type === 'cs:injectFiles'))
    assert.equal(
      env.tabMessages.some((entry) => entry.tabId === 99),
      false
    )
  })

  it('rejects bg:pushArchivePart from content-script sender without a valid numeric sender.tab.id', async () => {
    const env = installMockExtensionRuntime('chrome', CHROME_EXT_ID, `chrome-extension://${CHROME_EXT_ID}/`)
    const rawText = await makeArchivePartText()

    const badTabSender: RuntimeSenderLike = {
      id: CHROME_EXT_ID,
      tab: { url: 'https://chatgpt.com/' },
      url: 'https://chatgpt.com/'
    }

    const res = await handleBgRequest(
      { type: 'bg:pushArchivePart', rawText, intent: 'quick_inject', tabId: 99 },
      badTabSender
    )
    assert.equal(res.ok, false)
    assert.equal(res.error, 'Missing sender tab')
    assert.equal(env.tabQueries.length, 0)
    assert.equal(env.tabMessages.length, 0)
  })

  it('omits cross-tab pending archive metadata from content-script bg:pushArchivePart responses', async () => {
    installMockExtensionRuntime('chrome', CHROME_EXT_ID, `chrome-extension://${CHROME_EXT_ID}/`)

    const sidepanelSender: RuntimeSenderLike = {
      id: CHROME_EXT_ID,
      url: `chrome-extension://${CHROME_EXT_ID}/sidepanel/index.html`
    }
    const contentScriptSender: RuntimeSenderLike = {
      id: CHROME_EXT_ID,
      tab: { id: 42, url: 'https://chatgpt.com/' },
      url: 'https://chatgpt.com/',
      origin: 'https://chatgpt.com'
    }

    // Seed a pending multi-part archive from a privileged sidepanel session targeting another tab
    const secretParts = await makeMultiPartArchiveTexts('secret-other-tab.zip')
    const seedRes = await handleBgRequest(
      {
        type: 'bg:pushArchivePart',
        rawText: secretParts[0],
        intent: 'workbench_load',
        customName: 'confidential-bundle',
        tabId: 99
      },
      sidepanelSender
    )
    assert.equal(seedRes.ok, true)
    assert.equal(seedRes.complete, false)
    assert.equal(seedRes.pending?.name, 'secret-other-tab.zip')
    assert.equal(seedRes.pending?.tabId, 99)

    // 1) Content script completes its own single-part archive -> must not receive pending metadata
    const probeSinglePart = await makeArchivePartText('probe.txt', 'probe')
    const completeRes = await handleBgRequest(
      { type: 'bg:pushArchivePart', rawText: probeSinglePart, intent: 'quick_inject' },
      contentScriptSender
    )
    assert.equal(completeRes.ok, true)
    assert.equal(completeRes.complete, true)
    assert.equal('pending' in completeRes, false)
    assert.equal(completeRes.pending, undefined)

    // 2) Content script pushes a partial archive -> progress is returned for its own archive, but pending is omitted
    const ownMultiParts = await makeMultiPartArchiveTexts('own-partial.zip')
    const partialRes = await handleBgRequest(
      { type: 'bg:pushArchivePart', rawText: ownMultiParts[0], intent: 'quick_inject' },
      contentScriptSender
    )
    assert.equal(partialRes.ok, true)
    assert.equal(partialRes.complete, false)
    assert.equal(partialRes.progress?.name, 'own-partial.zip')
    assert.equal('pending' in partialRes, false)
    assert.equal(partialRes.pending, undefined)

    // 3) Content script triggers parse error -> error response must not leak pending metadata
    const errRes = await handleBgRequest(
      { type: 'bg:pushArchivePart', rawText: 'not-a-valid-cr-archive', intent: 'quick_inject' },
      contentScriptSender
    )
    assert.equal(errRes.ok, false)
    assert.equal('pending' in errRes, false)
    assert.equal(errRes.pending, undefined)

    // Privileged sidepanel still receives pending metadata when completing an archive
    const privilegedCompleteRes = await handleBgRequest(
      { type: 'bg:pushArchivePart', rawText: probeSinglePart, intent: 'workbench_load' },
      sidepanelSender
    )
    assert.equal(privilegedCompleteRes.ok, true)
    assert.equal(privilegedCompleteRes.complete, true)
    assert.equal('pending' in privilegedCompleteRes, true)
    assert.ok(privilegedCompleteRes.pending !== null && privilegedCompleteRes.pending !== undefined)
  })

  it('allows privileged Chrome sidepanel and Firefox sidebar senders to invoke privileged handlers', async () => {
    const rawText = await makeArchivePartText('panel.txt', 'from sidepanel')

    const cases: Array<{
      label: string
      namespace: 'chrome' | 'browser'
      runtimeId: string
      baseUrl: string
    }> = [
      {
        label: 'Chrome MV3 sidepanel',
        namespace: 'chrome',
        runtimeId: CHROME_EXT_ID,
        baseUrl: `chrome-extension://${CHROME_EXT_ID}/`
      },
      {
        label: 'Firefox MV3 sidebar',
        namespace: 'browser',
        runtimeId: FIREFOX_EXT_ID,
        baseUrl: `moz-extension://${FIREFOX_UUID}/`
      }
    ]

    for (const tc of cases) {
      const env = installMockExtensionRuntime(tc.namespace, tc.runtimeId, tc.baseUrl)
      const sidepanelSender: RuntimeSenderLike = {
        id: tc.runtimeId,
        url: `${tc.baseUrl}sidepanel/index.html`
      }

      const idRes = await handleBgRequest({ type: 'bg:getExtensionId' }, sidepanelSender)
      assert.equal(idRes.ok, true, tc.label)
      assert.equal(idRes.extensionId, tc.runtimeId, tc.label)

      const saveRes = await handleBgRequest(
        { type: 'bg:saveSettings', patch: { excludeSensitiveByDefault: false } },
        sidepanelSender
      )
      assert.equal(saveRes.ok, true, tc.label)
      assert.equal(saveRes.settings.excludeSensitiveByDefault, false, tc.label)
      assert.equal(env.storageSetCalls.length, 1, tc.label)

      const injectRes = await handleBgRequest(
        {
          type: 'bg:injectFiles',
          tabId: 99,
          files: [{ fileName: 'ok.txt', mimeType: 'text/plain', dataBase64: 'T0s=' }]
        },
        sidepanelSender
      )
      assert.equal(injectRes.ok, true, tc.label)
      assert.ok(
        env.tabMessages.some((entry) => entry.tabId === 99 && entry.message?.type === 'cs:injectFiles'),
        tc.label
      )

      const wbRes = await handleBgRequest(
        { type: 'bg:pushArchivePart', rawText, intent: 'workbench_load' },
        sidepanelSender
      )
      assert.equal(wbRes.ok, true, tc.label)
      assert.equal(wbRes.complete, true, tc.label)
      assert.equal(wbRes.intent, 'workbench_load', tc.label)
      assert.equal(typeof wbRes.zipBase64, 'string', tc.label)
      assert.ok(wbRes.zipBase64.length > 0, tc.label)

      const tabInfoRes = await handleBgRequest({ type: 'bg:getActiveTabInfo' }, sidepanelSender)
      assert.equal(tabInfoRes.ok, true, tc.label)
      assert.equal(tabInfoRes.tab?.id, 99, tc.label)

      // Verify runtime.connectNative spy is dynamically reachable for privileged callers (prevents false-positive auth tests)
      const nativeListRes = await handleBgRequest(
        { type: 'bg:nativeListItems', kind: 'all', query: '' },
        sidepanelSender
      )
      assert.equal(nativeListRes.ok, false, tc.label)
      assert.equal(env.nativeConnectCalls, 1, tc.label)
    }
  })

  it('allowlists bg:openSidePanel for content scripts on Chrome and Firefox, enforces sender tab, and returns gesture errors', async () => {
    // 1. Chrome content script -> calls chrome.sidePanel.open({ tabId: 42 })
    installMockExtensionRuntime('chrome', CHROME_EXT_ID, `chrome-extension://${CHROME_EXT_ID}/`)
    const openedChromeOpts: any[] = []
    ;(globalThis as any).chrome.sidePanel = {
      async open(opts: any) {
        openedChromeOpts.push(opts)
      }
    }

    const chromeContentSender: RuntimeSenderLike = {
      id: CHROME_EXT_ID,
      tab: { id: 42, windowId: 1, url: 'https://chatgpt.com/' },
      url: 'https://chatgpt.com/'
    }
    const okChrome = await handleBgRequest({ type: 'bg:openSidePanel' }, chromeContentSender)
    assert.equal(okChrome.ok, true)
    assert.deepEqual(openedChromeOpts, [{ tabId: 42 }])

    // Rejects untrusted sender
    const badOrigin = await handleBgRequest(
      { type: 'bg:openSidePanel' },
      { id: 'other-extension-id', tab: { id: 42, url: 'https://chatgpt.com/' }, url: 'https://chatgpt.com/' }
    )
    assert.equal(badOrigin.ok, false)
    assert.equal(badOrigin.error, 'Unauthorized sender')

    // Rejects content-script sender without numeric tab.id
    const missingTab = await handleBgRequest(
      { type: 'bg:openSidePanel' },
      { id: CHROME_EXT_ID, tab: { url: 'https://chatgpt.com/' }, url: 'https://chatgpt.com/' }
    )
    assert.equal(missingTab.ok, false)
    assert.equal(missingTab.error, 'Missing sender tab')

    // Propagates user-gesture rejection cleanly
    ;(globalThis as any).chrome.sidePanel.open = async () => {
      throw new Error('sidePanel.open() may only be called in response to a user gesture.')
    }
    const deniedChrome = await handleBgRequest({ type: 'bg:openSidePanel' }, chromeContentSender)
    assert.equal(deniedChrome.ok, false)
    assert.equal(deniedChrome.error, 'sidePanel.open() may only be called in response to a user gesture.')

    // 2. Firefox content script -> calls browser.sidebarAction.open()
    installMockExtensionRuntime('browser', FIREFOX_EXT_ID, `moz-extension://${FIREFOX_UUID}/`)
    let firefoxOpenCalls = 0
    ;(globalThis as any).browser.sidebarAction = {
      toggle: () => {},
      open: async () => {
        firefoxOpenCalls += 1
      }
    }
    const firefoxContentSender: RuntimeSenderLike = {
      id: FIREFOX_EXT_ID,
      tab: { id: 42, windowId: 1, url: 'https://claude.ai/' },
      url: 'https://claude.ai/'
    }
    const okFirefox = await handleBgRequest({ type: 'bg:openSidePanel' }, firefoxContentSender)
    assert.equal(okFirefox.ok, true)
    assert.equal(firefoxOpenCalls, 1)
  })
})
