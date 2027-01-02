import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { describe, it } from 'node:test'
import type {
  BgNativeListResponse,
  NativeBridgeStatus,
  NativeDbItemSummary,
  NativeDbStats
} from '../browser-extension/src/shared/messages'
import {
  formatLocalLibraryAnnouncement,
  formatLocalLibraryCountLabel,
  formatLocalLibraryDbMeta,
  formatLocalLibraryRowActionLabels,
  LOCAL_LIBRARY_MAX_REFRESH_WINDOW,
  LOCAL_LIBRARY_PAGE_SIZE,
  type LocalLibraryFilter,
  type LocalLibraryListRequest,
  LocalLibraryQueryController,
  type LocalLibraryStateSnapshot,
  type LocalLibraryStatusResponse,
  resolveLocalLibraryEmptyState
} from '../browser-extension/src/sidepanel/localLibraryController'

interface Deferred<T> {
  promise: Promise<T>
  resolve: (value: T) => void
  reject: (err: unknown) => void
}

function createDeferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void
  let reject!: (err: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

function makeItem(id: string, title: string, kind: NativeDbItemSummary['kind'] = 'code'): NativeDbItemSummary {
  return {
    id,
    kind,
    title,
    mime: 'text/plain',
    raw_size: 128,
    file_count: 1,
    media_count: 0,
    estimated_tokens: 32,
    pinned: false,
    created_at: 1700000000,
    updated_at: 1700000000,
    preview_text: title,
    blob_sha256: `sha-${id}`
  }
}

const SAMPLE_STATS: NativeDbStats = {
  total_items: 12,
  pinned_items: 2,
  total_raw_bytes: 2048,
  total_stored_bytes: 1024
}

describe('LocalLibraryQueryController', () => {
  it('ignores out-of-order responses from earlier requestSeq and preserves loading until latest settles', async () => {
    const req1 = createDeferred<BgNativeListResponse>()
    const req2 = createDeferred<BgNativeListResponse>()
    const req3 = createDeferred<BgNativeListResponse>()
    const calls: LocalLibraryFilter[] = []
    const snapshots: LocalLibraryStateSnapshot[] = []

    let callIdx = 0
    const controller = new LocalLibraryQueryController(
      {
        getStatus: async () => ({ ok: true, status: { connected: true, dbExists: true } }),
        listItems: async (filter) => {
          calls.push(filter)
          callIdx++
          if (callIdx === 1) return req1.promise
          if (callIdx === 2) return req2.promise
          return req3.promise
        }
      },
      {
        onStateChange: (snap) => snapshots.push(snap)
      }
    )

    controller.applyExternalStatus({ connected: true, dbExists: true })

    const p1 = controller.refresh({ trigger: 'search', filter: { query: 'alpha', kind: 'all' } })
    const p2 = controller.refresh({ trigger: 'filter', filter: { query: 'alpha', kind: 'image' } })
    const p3 = controller.refresh({ trigger: 'db_changed', filter: { query: 'beta', kind: 'image' } })

    assert.equal(calls.length, 3)
    assert.equal(controller.getSnapshot().loading, true)
    assert.equal(controller.getSnapshot().requestSeq, 3)

    // Request 1 resolves first -> stale, must not clear loading or apply items
    req1.resolve({ ok: true, connected: true, items: [makeItem('1', 'stale-alpha')], stats: SAMPLE_STATS })
    assert.equal(await p1, false)
    assert.equal(controller.getSnapshot().loading, true)
    assert.deepEqual(controller.getSnapshot().items, [])

    // Request 3 (latest) resolves before Request 2 -> must apply immediately and clear loading
    req3.resolve({ ok: true, connected: true, items: [makeItem('3', 'latest-beta', 'image')], stats: SAMPLE_STATS })
    assert.equal(await p3, true)
    assert.equal(controller.getSnapshot().loading, false)
    assert.deepEqual(
      controller.getSnapshot().items.map((i) => i.id),
      ['3']
    )

    // Request 2 fails late -> stale error must not overwrite latest results or loading state
    req2.reject(new Error('late timeout'))
    assert.equal(await p2, false)
    assert.equal(controller.getSnapshot().loading, false)
    assert.equal(controller.getSnapshot().connected, true)
    assert.equal(controller.getSnapshot().errorMessage, null)
    assert.deepEqual(
      controller.getSnapshot().items.map((i) => i.id),
      ['3']
    )
    assert.ok(snapshots.length >= 4)
  })

  it('skips bg:nativeStatus on connected search, filter, db_changed, and reset triggers', async () => {
    let statusCalls = 0
    const listCalls: LocalLibraryFilter[] = []

    const controller = new LocalLibraryQueryController(
      {
        getStatus: async () => {
          statusCalls++
          return { ok: true, status: { connected: true, dbExists: true } }
        },
        listItems: async (filter) => {
          listCalls.push(filter)
          return { ok: true, connected: true, items: [makeItem('a', 'item-a')], stats: SAMPLE_STATS }
        }
      },
      {
        onStateChange: () => {}
      }
    )

    // Initial tab open when not yet connected -> checks status once
    await controller.refresh({ trigger: 'tab', filter: { query: '', kind: 'all' } })
    assert.equal(statusCalls, 1)
    assert.equal(listCalls.length, 1)

    // Subsequent search, filter, db_changed, reset, tab while connected -> skip status
    await controller.refresh({ trigger: 'search', filter: { query: 'foo', kind: 'all' } })
    await controller.refresh({ trigger: 'filter', filter: { query: 'foo', kind: 'code' } })
    await controller.refresh({ trigger: 'db_changed', filter: { query: 'foo', kind: 'code' } })
    await controller.refresh({ trigger: 'reset', filter: { query: '', kind: 'all' } })
    await controller.refresh({ trigger: 'tab', filter: { query: '', kind: 'all' } })

    assert.equal(statusCalls, 1)
    assert.equal(listCalls.length, 6)

    // Manual refresh always forces status check
    await controller.refresh({ trigger: 'manual', filter: { query: '', kind: 'all' }, silent: false })
    assert.equal(statusCalls, 2)
    assert.equal(listCalls.length, 7)
  })

  it('falls back to bg:nativeStatus when bg:nativeListItems fails and updates disconnected UI state', async () => {
    let statusCalls = 0
    const statusUpdates: NativeBridgeStatus[] = []
    const userMessages: string[] = []

    const controller = new LocalLibraryQueryController(
      {
        getStatus: async () => {
          statusCalls++
          return {
            ok: true,
            status: {
              connected: false,
              errorCode: 'disconnected',
              diagnosticDetail: 'Native host exited'
            }
          }
        },
        listItems: async () => ({
          ok: false,
          connected: false,
          items: [],
          error: 'Native host exited'
        })
      },
      {
        onStateChange: () => {},
        onStatusUpdate: (status) => statusUpdates.push(status),
        onUserMessage: (msg) => userMessages.push(msg)
      }
    )

    controller.applyExternalStatus({ connected: true, dbExists: true })
    assert.equal(statusUpdates.length, 1)

    await controller.refresh({ trigger: 'search', filter: { query: 'crash', kind: 'all' } })

    assert.equal(statusCalls, 1)
    assert.equal(statusUpdates.length, 2)
    assert.equal(statusUpdates[1].connected, false)
    assert.equal(statusUpdates[1].errorCode, 'disconnected')

    const snap = controller.getSnapshot()
    assert.equal(snap.connected, false)
    assert.equal(snap.loading, false)
    assert.equal(formatLocalLibraryCountLabel(snap), '本地库记录 · 未连接')
    assert.equal(formatLocalLibraryDbMeta(snap), '等待连接')
    assert.equal(resolveLocalLibraryEmptyState(snap).kind, 'disconnected')
    assert.equal(resolveLocalLibraryEmptyState(snap).showReset, false)
    assert.equal(userMessages.length, 0)
  })

  it('reports read error when bg:nativeListItems fails but fallback bg:nativeStatus is still connected', async () => {
    const userMessages: string[] = []
    const controller = new LocalLibraryQueryController(
      {
        getStatus: async (): Promise<LocalLibraryStatusResponse> => ({
          ok: true,
          status: { connected: true, dbExists: true }
        }),
        listItems: async () => ({
          ok: false,
          connected: true,
          items: [],
          error: 'SQLite database is locked'
        })
      },
      {
        onStateChange: () => {},
        onUserMessage: (msg) => userMessages.push(msg)
      }
    )

    await controller.refresh({ trigger: 'manual', filter: { query: '', kind: 'all' }, silent: false })
    const snap = controller.getSnapshot()
    assert.equal(snap.connected, true)
    assert.equal(snap.errorMessage, 'SQLite database is locked')
    assert.equal(formatLocalLibraryCountLabel(snap), '本地库读取失败')
    assert.equal(formatLocalLibraryDbMeta(snap), '读取失败')
    assert.equal(resolveLocalLibraryEmptyState(snap).kind, 'error')
    assert.equal(resolveLocalLibraryEmptyState(snap).showReset, false)
    assert.equal(userMessages.length, 1)
  })

  it('clears stale stats to null and updates db meta when a subsequent refresh fails while still connected', async () => {
    let shouldFail = false
    let pendingRefresh: Deferred<BgNativeListResponse> | null = null
    const controller = new LocalLibraryQueryController(
      {
        getStatus: async (): Promise<LocalLibraryStatusResponse> => ({
          ok: true,
          status: { connected: true, dbExists: true }
        }),
        listItems: async () => {
          if (pendingRefresh) {
            return pendingRefresh.promise
          }
          if (shouldFail) {
            return {
              ok: false,
              connected: true,
              items: [],
              error: 'SQLite database is locked'
            }
          }
          return {
            ok: true,
            connected: true,
            items: [makeItem('1', 'cached-item')],
            stats: SAMPLE_STATS
          }
        }
      },
      {
        onStateChange: () => {}
      }
    )

    await controller.refresh({ trigger: 'tab', filter: { query: '', kind: 'all' } })
    assert.deepEqual(controller.getSnapshot().stats, SAMPLE_STATS)
    assert.equal(formatLocalLibraryDbMeta(controller.getSnapshot()), '总计 12 条 · 1 KB')

    // Active refresh while previous stats exist -> preserves formatted totals until settled
    pendingRefresh = createDeferred<BgNativeListResponse>()
    const pRefresh = controller.refresh({ trigger: 'manual', filter: { query: '', kind: 'all' }, silent: true })
    assert.equal(controller.getSnapshot().loading, true)
    assert.equal(formatLocalLibraryDbMeta(controller.getSnapshot()), '总计 12 条 · 1 KB')

    // Connected refresh fails -> replaces stale totals with error status label
    shouldFail = true
    pendingRefresh.resolve({
      ok: false,
      connected: true,
      items: [],
      error: 'SQLite database is locked'
    })
    await pRefresh
    pendingRefresh = null

    const snap = controller.getSnapshot()
    assert.equal(snap.connected, true)
    assert.equal(snap.errorMessage, 'SQLite database is locked')
    assert.equal(snap.stats, null)
    assert.deepEqual(snap.items, [])
    assert.equal(formatLocalLibraryDbMeta(snap), '读取失败')

    // Subsequent retry while stats is null -> returns null so prior label stays unchanged during loading
    shouldFail = false
    pendingRefresh = createDeferred<BgNativeListResponse>()
    const pRetry = controller.refresh({ trigger: 'manual', filter: { query: '', kind: 'all' }, silent: true })
    assert.equal(controller.getSnapshot().loading, true)
    assert.equal(formatLocalLibraryDbMeta(controller.getSnapshot()), null)
    pendingRefresh.resolve({
      ok: true,
      connected: true,
      items: [makeItem('1', 'cached-item')],
      stats: SAMPLE_STATS
    })
    await pRetry
    pendingRefresh = null
    assert.equal(formatLocalLibraryDbMeta(controller.getSnapshot()), '总计 12 条 · 1 KB')
  })

  it('preserves initial db meta text during initial loading and when connected response omits stats', async () => {
    const pendingInit = createDeferred<BgNativeListResponse>()
    const controller = new LocalLibraryQueryController(
      {
        getStatus: async (): Promise<LocalLibraryStatusResponse> => ({
          ok: true,
          status: { connected: true, dbExists: true }
        }),
        listItems: async () => pendingInit.promise
      },
      {
        onStateChange: () => {}
      }
    )

    controller.applyExternalStatus({ connected: true, dbExists: true })

    const pInit = controller.refresh({ trigger: 'tab', filter: { query: '', kind: 'all' } })
    assert.equal(controller.getSnapshot().loading, true)
    assert.equal(formatLocalLibraryDbMeta(controller.getSnapshot()), null)

    pendingInit.resolve({
      ok: true,
      connected: true,
      items: []
    })
    await pInit
    const settled = controller.getSnapshot()
    assert.equal(settled.connected, true)
    assert.equal(settled.loading, false)
    assert.equal(settled.errorMessage, null)
    assert.equal(settled.stats, null)
    assert.equal(formatLocalLibraryDbMeta(settled), null)
  })

  it('ignores late external status from boot probe after a query has already started', async () => {
    const statusUpdates: NativeBridgeStatus[] = []
    const controller = new LocalLibraryQueryController(
      {
        getStatus: async () => ({ ok: true, status: { connected: true, dbExists: true } }),
        listItems: async () => ({ ok: true, connected: true, items: [], stats: { ...SAMPLE_STATS, total_items: 0 } })
      },
      {
        onStateChange: () => {},
        onStatusUpdate: (s) => statusUpdates.push(s)
      }
    )

    await controller.refresh({ trigger: 'tab', filter: { query: '', kind: 'all' } })
    const applied = controller.applyExternalStatus({ connected: false, errorCode: 'timeout' })
    assert.equal(applied, false)
    assert.equal(controller.getSnapshot().connected, true)
    assert.equal(statusUpdates.length, 1)
  })

  it('distinguishes loading, empty_library, and zero_match empty states accurately', async () => {
    const pendingList = createDeferred<BgNativeListResponse>()
    const snapshots: LocalLibraryStateSnapshot[] = []
    let responseMode: 'empty_db' | 'zero_match' = 'empty_db'

    const controller = new LocalLibraryQueryController(
      {
        getStatus: async () => ({ ok: true, status: { connected: true, dbExists: true } }),
        listItems: async () => {
          if (responseMode === 'empty_db') {
            return pendingList.promise
          }
          return {
            ok: true,
            connected: true,
            items: [],
            stats: SAMPLE_STATS
          }
        }
      },
      {
        onStateChange: (s) => snapshots.push(s)
      }
    )

    controller.applyExternalStatus({ connected: true, dbExists: true })

    // Initial load in flight
    const pInit = controller.refresh({ trigger: 'tab', filter: { query: '', kind: 'all' } })
    const loadingSnap = controller.getSnapshot()
    assert.equal(loadingSnap.loading, true)
    assert.equal(formatLocalLibraryCountLabel(loadingSnap), '本地库记录 · 加载中…')
    assert.equal(resolveLocalLibraryEmptyState(loadingSnap).kind, 'loading')
    assert.equal(resolveLocalLibraryEmptyState(loadingSnap).showReset, false)

    // Connected empty database with no active filters -> empty_library without reset button
    pendingList.resolve({
      ok: true,
      connected: true,
      items: [],
      stats: { total_items: 0, pinned_items: 0, total_raw_bytes: 0, total_stored_bytes: 0 }
    })
    await pInit
    const emptyDbSnap = controller.getSnapshot()
    assert.equal(formatLocalLibraryCountLabel(emptyDbSnap), '本地库记录 · 0 条')
    const emptyDbState = resolveLocalLibraryEmptyState(emptyDbSnap)
    assert.equal(emptyDbState.kind, 'empty_library')
    assert.equal(emptyDbState.showReset, false)
    assert.ok(emptyDbState.hint.includes('ClipRelay 桌面端'))

    // Connected with active search query and 0 matches -> zero_match with reset button
    responseMode = 'zero_match'
    await controller.refresh({ trigger: 'search', filter: { query: 'nonexistent', kind: 'all' } })
    const zeroQueryState = resolveLocalLibraryEmptyState(controller.getSnapshot())
    assert.equal(zeroQueryState.kind, 'zero_match')
    assert.equal(zeroQueryState.showReset, true)

    // Connected with active category filter and 0 matches -> zero_match with reset button
    await controller.refresh({ trigger: 'filter', filter: { query: '', kind: 'image' } })
    const zeroKindState = resolveLocalLibraryEmptyState(controller.getSnapshot())
    assert.equal(zeroKindState.kind, 'zero_match')
    assert.equal(zeroKindState.showReset, true)
  })

  it('keeps initial sidepanel markup free of premature 0-count text, exposes persistent live regions, and respects reduced motion in CSS', () => {
    const htmlPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/index.html')
    const cssPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/styles.css')
    const html = fs.readFileSync(htmlPath, 'utf8')
    const css = fs.readFileSync(cssPath, 'utf8')

    assert.equal(html.includes('本地库记录 · 0 条'), false)
    assert.equal(html.includes('id="lib-item-list" class="card file-list" aria-busy="false"'), true)
    assert.equal(html.includes('id="btn-lib-refresh" class="link" type="button" aria-busy="false"'), true)
    assert.match(
      html,
      /<div[^>]*id="lib-bridge-pill"[^>]*role="status"[^>]*aria-live="polite"[^>]*aria-atomic="true"[^>]*>/
    )
    assert.match(
      html,
      /<span[^>]*id="lib-count-label"[^>]*role="status"[^>]*aria-live="polite"[^>]*aria-atomic="true"[^>]*>/
    )
    assert.equal(
      html.includes(
        '<div id="lib-status-announcer" class="sr-only" role="status" aria-live="polite" aria-atomic="true"></div>'
      ),
      true
    )
    assert.equal(
      html.includes(
        '<div id="lib-error-announcer" class="sr-only" role="alert" aria-live="assertive" aria-atomic="true"></div>'
      ),
      true
    )
    assert.equal(css.includes('@keyframes lib-shimmer'), true)
    assert.equal(css.includes('.lib-skeleton-tile'), true)
    assert.equal(css.includes('prefers-reduced-motion: reduce'), true)
  })

  it('formats live announcements for every empty and error state while staying silent during loading and non-empty results', async () => {
    const userMessages: string[] = []
    let mode: 'connected_items' | 'empty_library' | 'zero_match' | 'silent_error' | 'disconnected' = 'connected_items'
    const pending = createDeferred<BgNativeListResponse>()
    let holdFirst = true

    const controller = new LocalLibraryQueryController(
      {
        getStatus: async () => {
          if (mode === 'disconnected') {
            return {
              ok: true,
              status: { connected: false, errorCode: 'disconnected', diagnosticDetail: 'Native host exited' }
            }
          }
          return { ok: true, status: { connected: true, dbExists: true } }
        },
        listItems: async () => {
          if (holdFirst) {
            holdFirst = false
            return pending.promise
          }
          if (mode === 'connected_items') {
            return { ok: true, connected: true, items: [makeItem('1', 'README.md')], stats: SAMPLE_STATS }
          }
          if (mode === 'empty_library' || mode === 'zero_match') {
            return { ok: true, connected: true, items: [], stats: SAMPLE_STATS }
          }
          return { ok: false, connected: mode === 'silent_error', items: [], error: 'SQLite database is locked' }
        }
      },
      {
        onStateChange: () => {},
        onUserMessage: (msg) => userMessages.push(msg)
      }
    )

    controller.applyExternalStatus({ connected: true, dbExists: true })

    // Loading state -> null (handled by #lib-count-label + aria-busy)
    const pInit = controller.refresh({ trigger: 'tab', filter: { query: '', kind: 'all' } })
    assert.equal(formatLocalLibraryAnnouncement(controller.getSnapshot()), null)

    // Non-empty results -> null (handled by #lib-count-label)
    pending.resolve({ ok: true, connected: true, items: [makeItem('1', 'README.md')], stats: SAMPLE_STATS })
    await pInit
    assert.equal(formatLocalLibraryAnnouncement(controller.getSnapshot()), null)

    // Empty library -> polite announcement
    mode = 'empty_library'
    await controller.refresh({ trigger: 'tab', filter: { query: '', kind: 'all' } })
    const emptyAnnouncement = formatLocalLibraryAnnouncement(controller.getSnapshot())
    assert.deepEqual(emptyAnnouncement, {
      politeness: 'polite',
      text: '本地资料库还没有保存的记录。在 ClipRelay 桌面端粘贴或拖入代码、图片或文件后，即可在此快速搜索并一键注入 AI 对话。'
    })

    // Zero match -> polite announcement
    mode = 'zero_match'
    await controller.refresh({ trigger: 'search', filter: { query: 'missing', kind: 'all' } })
    const zeroMatchAnnouncement = formatLocalLibraryAnnouncement(controller.getSnapshot())
    assert.deepEqual(zeroMatchAnnouncement, {
      politeness: 'polite',
      text: '当前筛选条件下没有匹配的记录。未找到匹配当前搜索词或分类的本地资料库记录，可调整条件或一键重置筛选。'
    })

    // Silent non-manual read failure -> assertive announcement without triggering onUserMessage (#status-bar)
    mode = 'silent_error'
    await controller.refresh({ trigger: 'search', filter: { query: 'boom', kind: 'all' } })
    assert.equal(userMessages.length, 0)
    const errorAnnouncement = formatLocalLibraryAnnouncement(controller.getSnapshot())
    assert.deepEqual(errorAnnouncement, {
      politeness: 'assertive',
      text: '暂时无法读取本地资料库。请确认 ClipRelay 桌面端正常运行，然后点击「刷新」重试。'
    })

    // Disconnected -> polite announcement
    mode = 'disconnected'
    await controller.refresh({ trigger: 'filter', filter: { query: '', kind: 'image' } })
    const disconnectedAnnouncement = formatLocalLibraryAnnouncement(controller.getSnapshot())
    assert.deepEqual(disconnectedAnnouncement, {
      politeness: 'polite',
      text: '与 ClipRelay 桌面端的连接已断开。请点击「刷新」重新连接；如果移动过应用文件夹，请在 ClipRelay 设置中点击「重新连接」。'
    })
  })

  it('formats item-scoped row action labels for normal, redacted, and blank titles', () => {
    const normal = formatLocalLibraryRowActionLabels('auth-config.ts', false)
    assert.deepEqual(normal, {
      inject: '注入 auth-config.ts',
      load: '将 auth-config.ts 加载到工作台'
    })
    assert.equal(normal.inject.startsWith('注入'), true)
    assert.equal(normal.load.includes('工作台'), true)

    const redacted = formatLocalLibraryRowActionLabels('  .env.production  ', true)
    assert.deepEqual(redacted, {
      inject: '脱敏注入 .env.production',
      load: '将 .env.production 加载到工作台'
    })
    assert.equal(redacted.inject.startsWith('脱敏注入'), true)

    const blank = formatLocalLibraryRowActionLabels('   ', false)
    assert.deepEqual(blank, {
      inject: '注入 未命名记录',
      load: '将 未命名记录 加载到工作台'
    })

    const blankRedacted = formatLocalLibraryRowActionLabels('', true)
    assert.deepEqual(blankRedacted, {
      inject: '脱敏注入 未命名记录',
      load: '将 未命名记录 加载到工作台'
    })
  })

  it('loads 50-item pages incrementally, deduplicates overlapping IDs, and formats totalMatched count', async () => {
    const requests: LocalLibraryListRequest[] = []
    const controller = new LocalLibraryQueryController(
      {
        getStatus: async () => ({ ok: true, status: { connected: true, dbExists: true } }),
        listItems: async (req) => {
          requests.push(req)
          if ((req.offset ?? 0) === 0) {
            return {
              ok: true,
              connected: true,
              items: [makeItem('id-1', 'Clip 1'), makeItem('id-2', 'Clip 2'), makeItem('id-3', 'Clip 3')],
              stats: SAMPLE_STATS,
              totalMatched: 2000,
              hasMore: true,
              nextOffset: 3
            }
          }
          return {
            ok: true,
            connected: true,
            // Simulate concurrent desktop insert shifting 'id-3' into page 2
            items: [makeItem('id-3', 'Clip 3'), makeItem('id-4', 'Clip 4')],
            totalMatched: 2001,
            hasMore: false,
            nextOffset: 5
          }
        }
      },
      {
        onStateChange: () => {}
      }
    )

    controller.applyExternalStatus({ connected: true, dbExists: true })

    // Page 0 request
    await controller.refresh({ trigger: 'tab', filter: { query: '', kind: 'all' } })
    assert.equal(requests.length, 1)
    assert.equal(requests[0].offset, 0)
    assert.equal(requests[0].limit, LOCAL_LIBRARY_PAGE_SIZE)
    assert.equal(requests[0].includeStats, true)

    const snap0 = controller.getSnapshot()
    assert.equal(snap0.items.length, 3)
    assert.equal(snap0.totalMatched, 2000)
    assert.equal(snap0.hasMore, true)
    assert.equal(snap0.nextOffset, 3)
    assert.equal(snap0.loadingMore, false)
    assert.equal(formatLocalLibraryCountLabel(snap0), '本地库记录 · 已加载 3 / 2000 条')

    // Page 1 incremental append
    const appended = await controller.loadMore()
    assert.equal(appended, true)
    assert.equal(requests.length, 2)
    assert.equal(requests[1].offset, 3)
    assert.equal(requests[1].limit, LOCAL_LIBRARY_PAGE_SIZE)
    assert.equal(requests[1].includeStats, false)

    const snap1 = controller.getSnapshot()
    assert.deepEqual(
      snap1.items.map((i) => i.id),
      ['id-1', 'id-2', 'id-3', 'id-4']
    )
    assert.equal(snap1.totalMatched, 2001)
    assert.equal(snap1.hasMore, false)
    assert.equal(snap1.nextOffset, 5)
    assert.deepEqual(snap1.stats, SAMPLE_STATS)
    // When hasMore is false, count label must reflect actual rendered items (4), not stale drifted totalMatched (2001)
    assert.equal(formatLocalLibraryCountLabel(snap1), '本地库记录 · 4 条')

    // Further loadMore when hasMore is false is a no-op
    assert.equal(await controller.loadMore(), false)
    assert.equal(requests.length, 2)
  })

  it('preserves loaded window up to LOCAL_LIBRARY_MAX_REFRESH_WINDOW on db_changed while resetting to 50 on filter/manual', async () => {
    const requests: LocalLibraryListRequest[] = []
    const makeBatch = (offset: number, count: number) =>
      Array.from({ length: count }, (_, idx) => makeItem(`item-${offset + idx}`, `Item ${offset + idx}`))

    const controller = new LocalLibraryQueryController(
      {
        getStatus: async () => ({ ok: true, status: { connected: true, dbExists: true } }),
        listItems: async (req) => {
          requests.push(req)
          const offset = req.offset ?? 0
          const limit = req.limit ?? LOCAL_LIBRARY_PAGE_SIZE
          return {
            ok: true,
            connected: true,
            items: makeBatch(offset, limit),
            stats: SAMPLE_STATS,
            totalMatched: 500,
            hasMore: offset + limit < 500,
            nextOffset: offset + limit
          }
        }
      },
      { onStateChange: () => {} }
    )

    controller.applyExternalStatus({ connected: true, dbExists: true })

    // Load 3 pages (150 items)
    await controller.refresh({ trigger: 'tab', filter: { query: '', kind: 'all' } })
    await controller.loadMore()
    await controller.loadMore()
    assert.equal(controller.getSnapshot().items.length, 150)

    // db_changed with same filter refreshes 150 items instead of collapsing to 50
    await controller.refresh({ trigger: 'db_changed', filter: { query: '', kind: 'all' } })
    const dbChangedReq = requests[requests.length - 1]
    assert.equal(dbChangedReq.offset, 0)
    assert.equal(dbChangedReq.limit, 150)
    assert.equal(dbChangedReq.includeStats, true)
    assert.equal(controller.getSnapshot().items.length, 150)

    // Load 3 more pages (300 items > LOCAL_LIBRARY_MAX_REFRESH_WINDOW=250)
    await controller.loadMore()
    await controller.loadMore()
    await controller.loadMore()
    assert.equal(controller.getSnapshot().items.length, 300)

    // db_changed caps refresh window at LOCAL_LIBRARY_MAX_REFRESH_WINDOW (250)
    await controller.refresh({ trigger: 'db_changed', filter: { query: '', kind: 'all' } })
    const cappedReq = requests[requests.length - 1]
    assert.equal(cappedReq.offset, 0)
    assert.equal(cappedReq.limit, LOCAL_LIBRARY_MAX_REFRESH_WINDOW)
    assert.equal(controller.getSnapshot().items.length, LOCAL_LIBRARY_MAX_REFRESH_WINDOW)

    // Filter change resets limit back to LOCAL_LIBRARY_PAGE_SIZE (50)
    await controller.refresh({ trigger: 'filter', filter: { query: '', kind: 'code' } })
    const filterReq = requests[requests.length - 1]
    assert.equal(filterReq.offset, 0)
    assert.equal(filterReq.limit, LOCAL_LIBRARY_PAGE_SIZE)
  })

  it('surfaces loadMore transient errors while preserving loaded items and detects Native Bridge disconnects', async () => {
    let mode: 'ok' | 'transient_error' | 'disconnect_status' = 'ok'
    const userMessages: string[] = []
    const statusUpdates: NativeBridgeStatus[] = []
    let listCalls = 0

    const controller = new LocalLibraryQueryController(
      {
        getStatus: async () => {
          if (mode === 'disconnect_status') {
            return { ok: true, status: { connected: false, errorCode: 'disconnected' } }
          }
          return { ok: true, status: { connected: true, dbExists: true } }
        },
        listItems: async (req) => {
          listCalls++
          if ((req.offset ?? 0) === 0) {
            return {
              ok: true,
              connected: true,
              items: [makeItem('p1', 'Page 1 Item')],
              stats: SAMPLE_STATS,
              totalMatched: 100,
              hasMore: true,
              nextOffset: 1
            }
          }
          if (mode === 'transient_error') {
            return { ok: false, connected: true, items: [], error: 'SQLITE_BUSY: database locked' }
          }
          if (mode === 'disconnect_status') {
            throw new Error('Native host has exited.')
          }
          return {
            ok: true,
            connected: true,
            items: [makeItem('p2', 'Page 2 Item')],
            totalMatched: 100,
            hasMore: true,
            nextOffset: 2
          }
        }
      },
      {
        onStateChange: () => {},
        onStatusUpdate: (s) => statusUpdates.push(s),
        onUserMessage: (msg) => userMessages.push(msg)
      }
    )

    controller.applyExternalStatus({ connected: true, dbExists: true })
    await controller.refresh({ trigger: 'tab', filter: { query: '', kind: 'all' } })
    assert.equal(controller.getSnapshot().items.length, 1)

    // 1. Transient error while still connected: keeps loaded items, sets loadMoreError, notifies user
    mode = 'transient_error'
    assert.equal(await controller.loadMore(), false)
    const errSnap = controller.getSnapshot()
    assert.equal(errSnap.connected, true)
    assert.equal(errSnap.loadingMore, false)
    assert.equal(errSnap.hasMore, true)
    assert.equal(errSnap.items.length, 1)
    assert.equal(errSnap.loadMoreError, 'SQLITE_BUSY: database locked')
    assert.equal(userMessages.length, 1)
    assert.ok(userMessages[0].includes('加载更多记录失败'))

    // Retrying succeeds and clears loadMoreError
    mode = 'ok'
    assert.equal(await controller.loadMore(), true)
    const recoveredSnap = controller.getSnapshot()
    assert.equal(recoveredSnap.loadMoreError, null)
    assert.deepEqual(
      recoveredSnap.items.map((i) => i.id),
      ['p1', 'p2']
    )

    // 2. Host disconnects during loadMore: transitions to disconnected and stops further loadMore calls
    mode = 'disconnect_status'
    assert.equal(await controller.loadMore(), false)
    const discSnap = controller.getSnapshot()
    assert.equal(discSnap.connected, false)
    assert.equal(discSnap.hasMore, false)
    assert.equal(discSnap.loadingMore, false)
    assert.equal(discSnap.loadMoreError, null)
    assert.equal(statusUpdates[statusUpdates.length - 1]?.connected, false)

    const callsBeforeNoop = listCalls
    assert.equal(await controller.loadMore(), false)
    assert.equal(listCalls, callsBeforeNoop)
  })

  it('resets pagination to offset 0 on filter/db_changed refresh and discards stale in-flight loadMore responses', async () => {
    const page1Deferred = createDeferred<BgNativeListResponse>()
    const requests: LocalLibraryListRequest[] = []

    const controller = new LocalLibraryQueryController(
      {
        getStatus: async () => ({ ok: true, status: { connected: true, dbExists: true } }),
        listItems: async (req) => {
          requests.push(req)
          if (req.offset === 0 && req.kind === 'all') {
            return {
              ok: true,
              connected: true,
              items: [makeItem('a1', 'All 1'), makeItem('a2', 'All 2')],
              stats: SAMPLE_STATS,
              totalMatched: 100,
              hasMore: true,
              nextOffset: 2
            }
          }
          if (req.offset === 2 && req.kind === 'all') {
            return page1Deferred.promise
          }
          return {
            ok: true,
            connected: true,
            items: [makeItem('img1', 'Only Image', 'image')],
            stats: SAMPLE_STATS,
            totalMatched: 1,
            hasMore: false,
            nextOffset: 1
          }
        }
      },
      {
        onStateChange: () => {}
      }
    )

    controller.applyExternalStatus({ connected: true, dbExists: true })

    await controller.refresh({ trigger: 'tab', filter: { query: '', kind: 'all' } })
    const seqBefore = controller.getSnapshot().requestSeq

    // Start loadMore, then interrupt with a kind filter change before page 1 resolves
    const loadMorePromise = controller.loadMore()
    assert.equal(controller.getSnapshot().loadingMore, true)

    await controller.refresh({ trigger: 'filter', filter: { query: '', kind: 'image' } })
    const snapAfterFilter = controller.getSnapshot()
    assert.ok(snapAfterFilter.requestSeq > seqBefore)
    assert.equal(snapAfterFilter.loadingMore, false)
    assert.equal(requests[requests.length - 1].offset, 0)
    assert.equal(requests[requests.length - 1].includeStats, true)
    assert.deepEqual(
      snapAfterFilter.items.map((i) => i.id),
      ['img1']
    )

    // Late page 1 response resolves -> must be discarded
    page1Deferred.resolve({
      ok: true,
      connected: true,
      items: [makeItem('a3', 'Stale Page 2')],
      totalMatched: 100,
      hasMore: true,
      nextOffset: 3
    })
    assert.equal(await loadMorePromise, false)

    const finalSnap = controller.getSnapshot()
    assert.deepEqual(
      finalSnap.items.map((i) => i.id),
      ['img1']
    )
    assert.equal(finalSnap.totalMatched, 1)
    assert.equal(finalSnap.hasMore, false)
    assert.equal(finalSnap.loadingMore, false)
  })
})
