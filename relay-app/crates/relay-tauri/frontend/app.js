;(() => {
  const tauri = window.__TAURI__
  const invoke = tauri.core.invoke
  const listen = tauri.event.listen
  const systemDarkMedia = window.matchMedia('(prefers-color-scheme: dark)')
  const reducedMotionMedia = window.matchMedia('(prefers-reduced-motion: reduce)')
  const colorSchemeMeta = document.querySelector('meta[name="color-scheme"]')

  const ICONS = {
    zap: '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><path d="M13 2 3 14h9l-1 8 10-12h-9l1-8z" /></svg>',
    star: '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><polygon points="12 2 15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2" /></svg>',
    starFilled:
      '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24" style="fill:currentColor"><polygon points="12 2 15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2" /></svg>',
    x: '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><path d="M18 6 6 18" /><path d="m6 6 12 12" /></svg>',
    archive:
      '<svg class="ic" aria-hidden="true" viewBox="0 0 24 24"><path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z" /><path d="m3.3 7 8.7 5 8.7-5" /><path d="M12 22V12" /></svg>',
    code: '<svg class="ic" aria-hidden="true" viewBox="0 0 24 24"><polyline points="16 18 22 12 16 6" /><polyline points="8 6 2 12 8 18" /></svg>',
    image:
      '<svg class="ic" aria-hidden="true" viewBox="0 0 24 24"><rect width="18" height="18" x="3" y="3" rx="2" ry="2" /><circle cx="9" cy="9" r="2" /><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21" /></svg>',
    file: '<svg class="ic" aria-hidden="true" viewBox="0 0 24 24"><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z" /><path d="M14 2v4a2 2 0 0 0 2 2h4" /></svg>',
    text: '<svg class="ic" aria-hidden="true" viewBox="0 0 24 24"><path d="M17 6.1H3" /><path d="M21 12.1H3" /><path d="M15.1 18H3" /></svg>',
    folder:
      '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z" /></svg>',
    chevron: '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><path d="m9 18 6-6-6-6" /></svg>',
    copy: '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><rect width="14" height="14" x="8" y="8" rx="2" ry="2" /><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2" /></svg>',
    save: '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><path d="M15.2 3a2 2 0 0 1 1.4.6l3.8 3.8a2 2 0 0 1 .6 1.4V19a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z" /><path d="M17 21v-7a1 1 0 0 0-1-1H8a1 1 0 0 0-1 1v7" /><path d="M7 3v4a1 1 0 0 0 1 1h7" /></svg>',
    pdf: '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z" /><path d="M14 2v4a2 2 0 0 0 2 2h4" /></svg>',
    fileSm:
      '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z" /><path d="M14 2v4a2 2 0 0 0 2 2h4" /></svg>',
    imgSm:
      '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><rect width="18" height="18" x="3" y="3" rx="2" ry="2" /><circle cx="9" cy="9" r="2" /><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21" /></svg>',
    binSm:
      '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z" /></svg>',
    upload:
      '<svg class="ic" aria-hidden="true" viewBox="0 0 24 24"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" /><polyline points="17 8 12 3 7 8" /><line x1="12" x2="12" y1="3" y2="15" /></svg>'
  }

  const KIND_INFO = {
    archive: { label: '归档', icon: ICONS.archive },
    code: { label: '代码', icon: ICONS.code },
    image: { label: '图片', icon: ICONS.image },
    file: { label: '文件', icon: ICONS.file },
    text: { label: '文本', icon: ICONS.text }
  }

  const FILTERS = [
    ['all', '全部'],
    ['archive', '归档'],
    ['image', '图片'],
    ['file', '文件'],
    ['text', '文本'],
    ['pinned', '置顶']
  ]

  const state = {
    items: [],
    stats: { totalItems: 0, pinnedItems: 0, totalRawBytes: 0, totalStoredBytes: 0 },
    settings: {
      dark_mode: false,
      theme_mode: null,
      auto_capture: false,
      always_on_top: false,
      max_items: 200,
      max_total_mb: 500,
      max_archive_mb: 50,
      chunk_size_mb: 6,
      exclude_sensitive_by_default: true,
      window_width: 1060,
      window_height: 680,
      filter_kind: 'all',
      selected_item_id: null
    },
    dbPath: '',
    searchQuery: '',
    treeFilter: '',
    selectedId: null,
    checkedIds: new Set(),
    collapsedDirs: new Set(),
    focusedTreeKey: null,
    activePreview: null,
    previewRequestSeq: 0,
    imageActualSize: false,
    multipart: null,
    busyCount: 0,
    toastTimer: null
  }

  const el = {
    appShell: document.getElementById('app'),
    topbar: document.querySelector('.topbar'),
    btnWinMin: document.getElementById('btn-win-min'),
    btnWinMax: document.getElementById('btn-win-max'),
    winIcMax: document.getElementById('win-ic-max'),
    winIcRestore: document.getElementById('win-ic-restore'),
    btnWinClose: document.getElementById('btn-win-close'),
    btnPaste: document.getElementById('btn-paste'),
    btnExportAi: document.getElementById('btn-export-ai'),
    exportBtnLabel: document.getElementById('export-btn-label'),
    btnAddMenu: document.getElementById('btn-add-menu'),
    addMenu: document.getElementById('add-menu'),
    btnFolder: document.getElementById('btn-folder'),
    btnFiles: document.getElementById('btn-files'),
    btnAuto: document.getElementById('btn-auto'),
    autoLabel: document.getElementById('auto-label'),
    btnPinWin: document.getElementById('btn-pin-win'),
    btnClear: document.getElementById('btn-clear'),
    btnTheme: document.getElementById('btn-theme'),
    themeSun: document.getElementById('theme-icon-sun'),
    themeMoon: document.getElementById('theme-icon-moon'),
    btnSettings: document.getElementById('btn-settings'),
    sidebar: document.getElementById('sidebar'),
    sidebarResizer: document.getElementById('sidebar-resizer'),
    searchInput: document.getElementById('search-input'),
    searchClear: document.getElementById('search-clear'),
    filterPills: document.getElementById('filter-pills'),
    comboBanner: document.getElementById('combo-banner'),
    comboCountText: document.getElementById('combo-count-text'),
    btnClearChecked: document.getElementById('btn-clear-checked'),
    queueList: document.getElementById('queue-list'),
    inspectorBody: document.getElementById('inspector-body'),
    multipartPanel: document.getElementById('multipart-panel'),
    busySpinner: document.getElementById('busy-spinner'),
    statusText: document.getElementById('status-text'),
    statusStats: document.getElementById('status-stats'),
    toast: document.getElementById('toast'),
    toastIcOk: document.getElementById('toast-ic-ok'),
    toastIcErr: document.getElementById('toast-ic-err'),
    toastMsg: document.getElementById('toast-msg'),
    dropOverlay: document.getElementById('drop-overlay'),
    settingsModal: document.getElementById('settings-modal'),
    btnCloseSettings: document.getElementById('btn-close-settings'),
    settingsDbPath: document.getElementById('settings-db-path'),
    setThemeMode: document.getElementById('set-theme-mode'),
    setMaxArchive: document.getElementById('set-max-archive'),
    setChunkSize: document.getElementById('set-chunk-size'),
    setMaxItems: document.getElementById('set-max-items'),
    setMaxTotal: document.getElementById('set-max-total'),
    setExcludeSensitive: document.getElementById('set-exclude-sensitive')
  }

  const SIDEBAR_MIN_WIDTH = 250
  const SIDEBAR_MAX_WIDTH = 480
  const SIDEBAR_DEFAULT_WIDTH = 318

  const INTERACTIVE_ARIA_ROLES = new Set([
    'button',
    'link',
    'checkbox',
    'radio',
    'switch',
    'tab',
    'menuitem',
    'menuitemcheckbox',
    'menuitemradio',
    'option',
    'treeitem',
    'combobox',
    'listbox',
    'slider',
    'spinbutton',
    'textbox',
    'searchbox',
    'separator'
  ])

  function isInteractiveForEnter(node) {
    if (!node || node === document.body || node === document.documentElement) return false
    const tag = node.tagName
    if (
      tag === 'BUTTON' ||
      tag === 'A' ||
      tag === 'SUMMARY' ||
      tag === 'INPUT' ||
      tag === 'TEXTAREA' ||
      tag === 'SELECT'
    ) {
      return true
    }
    if (node.isContentEditable) return true
    const role = (node.getAttribute?.('role') || '').trim().toLowerCase()
    return Boolean(role && INTERACTIVE_ARIA_ROLES.has(role))
  }

  function isSettingsOpen() {
    return Boolean(el.settingsModal?.open)
  }

  function getSidebarWidth() {
    const inline = Number.parseInt(el.sidebar.style.width, 10)
    if (Number.isFinite(inline)) return inline
    const rect = el.sidebar.getBoundingClientRect()
    return rect.width > 0 ? Math.round(rect.width) : SIDEBAR_DEFAULT_WIDTH
  }

  function applySidebarWidth(width, persist = false) {
    const clamped = Math.min(SIDEBAR_MAX_WIDTH, Math.max(SIDEBAR_MIN_WIDTH, Math.round(width)))
    el.sidebar.style.width = `${clamped}px`
    el.sidebarResizer.setAttribute('aria-valuenow', String(clamped))
    if (persist && state.settings) {
      state.settings.sidebar_width = clamped
      persistSettings(false)
    }
    return clamped
  }

  function formatBytes(bytes) {
    if (!bytes) return '0 B'
    if (bytes < 1024) return `${bytes} B`
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
    return `${(bytes / (1024 * 1024)).toFixed(2)} MB`
  }

  function formatTime(ms) {
    const d = new Date(ms)
    const pad = (n) => String(n).padStart(2, '0')
    return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`
  }

  function escapeHtml(str) {
    return str.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;')
  }

  function isImagePath(path) {
    return /\.(png|jpe?g|gif|webp|bmp|svg|ico)$/i.test(path)
  }

  function setStatus(text, isError = false) {
    el.statusText.textContent = text
    el.statusText.classList.toggle('error', isError)
  }

  function showToast(text, isError = false) {
    if (state.toastTimer) clearTimeout(state.toastTimer)
    el.toastMsg.textContent = text
    el.toastIcOk.classList.toggle('hidden', isError)
    el.toastIcErr.classList.toggle('hidden', !isError)
    el.toast.classList.remove('hidden')
    state.toastTimer = setTimeout(() => {
      el.toast.classList.add('hidden')
    }, 2800)
  }

  function setBusy(delta) {
    state.busyCount = Math.max(0, state.busyCount + delta)
    el.busySpinner.classList.toggle('hidden', state.busyCount === 0)
  }

  function effectiveTheme() {
    const mode = state.settings.theme_mode
    if (mode === 'dark' || mode === 'light') return mode
    return systemDarkMedia.matches ? 'dark' : 'light'
  }

  function applyTheme() {
    const theme = effectiveTheme()
    const isDark = theme === 'dark'
    document.documentElement.dataset.theme = theme
    if (colorSchemeMeta) {
      const mode = state.settings.theme_mode
      colorSchemeMeta.setAttribute('content', mode === 'light' || mode === 'dark' ? mode : 'light dark')
    }
    el.themeSun.classList.toggle('hidden', !isDark)
    el.themeMoon.classList.toggle('hidden', isDark)
    el.btnTheme.title = isDark ? '切换为浅色主题' : '切换为深色主题'
  }

  let activeThemeTransition = null

  function applyThemeWithTransition(originEl) {
    const prevTheme = document.documentElement.dataset.theme
    const nextTheme = effectiveTheme()
    if (prevTheme === nextTheme || reducedMotionMedia.matches || typeof document.startViewTransition !== 'function') {
      applyTheme()
      return
    }

    if (activeThemeTransition) {
      try {
        activeThemeTransition.skipTransition?.()
      } catch {}
      activeThemeTransition = null
    }

    const root = document.documentElement
    root.classList.remove('theme-circle-transition', 'theme-fade-transition')

    if (originEl && typeof originEl.getBoundingClientRect === 'function') {
      const rect = originEl.getBoundingClientRect()
      const x = rect.left + rect.width / 2
      const y = rect.top + rect.height / 2
      const maxRadius = Math.hypot(Math.max(x, window.innerWidth - x), Math.max(y, window.innerHeight - y))

      root.classList.add('theme-circle-transition')
      try {
        const transition = document.startViewTransition(() => {
          applyTheme()
        })
        activeThemeTransition = transition
        transition.ready
          .then(() => {
            root.animate(
              {
                clipPath: [`circle(0px at ${x}px ${y}px)`, `circle(${maxRadius}px at ${x}px ${y}px)`]
              },
              {
                duration: 380,
                easing: 'cubic-bezier(0.22, 1, 0.36, 1)',
                pseudoElement: '::view-transition-new(root)'
              }
            )
          })
          .catch(() => {})
        transition.finished
          .catch(() => {})
          .finally(() => {
            if (activeThemeTransition === transition) {
              root.classList.remove('theme-circle-transition')
              activeThemeTransition = null
            }
          })
      } catch {
        root.classList.remove('theme-circle-transition')
        applyTheme()
      }
      return
    }

    // 设置弹窗或系统深浅色自动变化时采用柔和全局交叉淡入淡出
    root.classList.add('theme-fade-transition')
    try {
      const transition = document.startViewTransition(() => {
        applyTheme()
      })
      activeThemeTransition = transition
      transition.finished
        .catch(() => {})
        .finally(() => {
          if (activeThemeTransition === transition) {
            root.classList.remove('theme-fade-transition')
            activeThemeTransition = null
          }
        })
    } catch {
      root.classList.remove('theme-fade-transition')
      applyTheme()
    }
  }

  function syncControls() {
    el.btnAuto.classList.toggle('active', state.settings.auto_capture)
    el.autoLabel.textContent = state.settings.auto_capture ? '自动捕获: 开' : '自动捕获: 关'
    el.btnPinWin.classList.toggle('active', state.settings.always_on_top)
    el.btnPinWin.title = state.settings.always_on_top ? '取消窗口置顶' : '窗口总在最前'
  }

  function syncStatsBar() {
    const s = state.stats
    el.statusStats.textContent = `${s.totalItems} 条 (置顶 ${s.pinnedItems}) · 占用 ${formatBytes(s.totalStoredBytes)} · SQLite WAL`
  }

  function selectedItem() {
    return state.items.find((it) => it.id === state.selectedId) || null
  }

  function activeExportIds() {
    if (state.checkedIds.size > 0) {
      return state.items.filter((it) => state.checkedIds.has(it.id)).map((it) => it.id)
    }
    const sel = selectedItem()
    return sel ? [sel.id] : []
  }

  function getFilteredItems() {
    const q = state.searchQuery.trim().toLowerCase()
    const fk = state.settings.filter_kind
    return state.items.filter((it) => {
      if (fk === 'archive' && it.kind !== 'archive' && it.kind !== 'code') return false
      if (fk === 'image' && it.kind !== 'image') return false
      if (fk === 'file' && it.kind !== 'file') return false
      if (fk === 'text' && it.kind !== 'text') return false
      if (fk === 'pinned' && !it.pinned) return false
      if (!q) return true
      return (
        it.title.toLowerCase().includes(q) ||
        it.previewText.toLowerCase().includes(q) ||
        it.manifest.some((m) => m.path.toLowerCase().includes(q))
      )
    })
  }

  function countForFilter(key) {
    if (key === 'all') return state.items.length
    if (key === 'archive') return state.items.filter((i) => i.kind === 'archive' || i.kind === 'code').length
    if (key === 'pinned') return state.items.filter((i) => i.pinned).length
    return state.items.filter((i) => i.kind === key).length
  }

  function renderFilterPills() {
    const activeEl = document.activeElement
    const focusedFilter =
      activeEl && el.filterPills.contains(activeEl) ? activeEl.closest('[data-filter]')?.dataset.filter || null : null
    const activeKey = FILTERS.some(([k]) => k === state.settings.filter_kind)
      ? state.settings.filter_kind
      : FILTERS[0][0]

    el.filterPills.innerHTML = FILTERS.map(([key, label]) => {
      const isActive = activeKey === key
      const active = isActive ? ' active' : ''
      const cnt = countForFilter(key)
      return `<button class="seg-tab${active}" type="button" role="tab" aria-selected="${isActive ? 'true' : 'false'}" tabindex="${isActive ? '0' : '-1'}" data-filter="${key}">${label}<span class="seg-cnt">${cnt}</span></button>`
    }).join('')

    if (focusedFilter) {
      const targetTab =
        [...el.filterPills.querySelectorAll('[data-filter]')].find((b) => b.dataset.filter === focusedFilter) ||
        el.filterPills.querySelector('[tabindex="0"]')
      if (targetTab) targetTab.focus({ preventScroll: true })
    }
  }

  function renderComboBanner() {
    const n = state.checkedIds.size
    el.comboBanner.classList.toggle('hidden', n === 0)
    if (n > 0) {
      el.comboCountText.textContent = `已勾选 ${n} 项组合打包`
    }
  }

  function renderTopExportAndMultipart() {
    const ids = activeExportIds()
    const isCombo = state.checkedIds.size > 1
    el.btnExportAi.disabled = ids.length === 0
    el.exportBtnLabel.textContent = isCombo ? `合并 ${ids.length} 项送入 AI` : '复制送入 AI'

    if (!state.multipart || state.multipart.parts.length <= 1) {
      el.multipartPanel.classList.add('hidden')
      el.multipartPanel.innerHTML = ''
      return
    }
    const mp = state.multipart
    const total = mp.parts.length
    const nextIdx = (mp.lastCopiedIdx + 1) % total
    const pills = mp.parts
      .map((_, i) => {
        const done = mp.copiedParts.has(i) ? '✓ ' : ''
        const active = mp.lastCopiedIdx === i ? ' active' : ''
        return `<button class="part-btn${active}" type="button" data-part-idx="${i}">${done}片 ${i + 1}</button>`
      })
      .join('')
    el.multipartPanel.classList.remove('hidden')
    el.multipartPanel.innerHTML = `
      <strong>分片传输（${escapeHtml(mp.archiveName)} · ${mp.copiedParts.size}/${total} 已复制）：</strong>
      ${pills}
      <button class="btn btn-primary btn-xs" type="button" data-part-idx="${nextIdx}">复制下一片 (${nextIdx + 1}/${total})</button>
    `
  }

  function renderQueue() {
    const activeEl = document.activeElement
    let queueFocusInfo = null
    if (activeEl && el.queueList.contains(activeEl)) {
      const card = activeEl.closest('.queue-card')
      if (card) {
        const actEl = activeEl.closest('[data-act]')
        queueFocusInfo = {
          itemId: card.dataset.itemId || null,
          act: actEl ? actEl.dataset.act : null
        }
      }
    }

    renderFilterPills()
    renderComboBanner()
    const list = getFilteredItems()
    if (list.length === 0) {
      el.queueList.removeAttribute('role')
      el.queueList.removeAttribute('aria-label')
      el.queueList.innerHTML = `
        <div class="empty-state">
          <div class="empty-icon-wrap">${ICONS.upload}</div>
          <div class="empty-title">中转队列为空</div>
          <div class="empty-sub">按 Ctrl+V 粘贴剪贴板，或直接拖入项目文件夹 / 图片 / PDF</div>
        </div>
      `
      return
    }

    el.queueList.setAttribute('role', 'listbox')
    el.queueList.setAttribute('aria-label', '中转队列')
    const rovingId = list.some((it) => it.id === state.selectedId) ? state.selectedId : list[0].id

    el.queueList.innerHTML = list
      .map((item) => {
        const ki = KIND_INFO[item.kind] || KIND_INFO.text
        const isSelected = item.id === state.selectedId
        const isRoving = item.id === rovingId
        const isChecked = state.checkedIds.has(item.id)
        const mediaVisual = `<div class="queue-kind-icon">${ki.icon}</div>`
        const subMeta = `${item.fileCount > 1 ? `${item.fileCount} 文件` : escapeHtml(item.mime)} · ${formatBytes(item.rawSize)} · ${formatTime(item.updatedAt)}`
        return `
          <div class="queue-card${isSelected ? ' selected' : ''}" role="option" aria-selected="${isSelected ? 'true' : 'false'}" tabindex="${isRoving ? '0' : '-1'}" data-item-id="${escapeHtml(item.id)}">
            <input class="queue-check" type="checkbox" aria-label="勾选 ${escapeHtml(item.title)}" data-act="check" ${isChecked ? 'checked' : ''} />
            ${mediaVisual}
            <div class="queue-main">
              <div class="queue-title" title="${escapeHtml(item.title)}">${escapeHtml(item.title)}</div>
              <div class="queue-meta">${subMeta}</div>
            </div>
            <div class="queue-actions">
              <button class="card-act" type="button" data-act="export" title="一键复制送入 AI">${ICONS.zap}</button>
              <button class="card-act${item.pinned ? ' pinned' : ''}" type="button" data-act="pin" title="置顶（永不自动淘汰）">${item.pinned ? ICONS.starFilled : ICONS.star}</button>
              <button class="card-act danger" type="button" data-act="delete" title="删除">${ICONS.x}</button>
            </div>
          </div>
        `
      })
      .join('')

    if (queueFocusInfo) {
      const cards = [...el.queueList.querySelectorAll('.queue-card')]
      const matchedCard =
        cards.find((c) => c.dataset.itemId === queueFocusInfo.itemId) ||
        cards.find((c) => c.dataset.itemId === rovingId) ||
        cards[0]
      if (matchedCard) {
        let focusTarget = matchedCard
        if (queueFocusInfo.act && matchedCard.dataset.itemId === queueFocusInfo.itemId) {
          const matchedAct = [...matchedCard.querySelectorAll('[data-act]')].find(
            (n) => n.dataset.act === queueFocusInfo.act
          )
          if (matchedAct) focusTarget = matchedAct
        }
        focusTarget.focus({ preventScroll: true })
      }
    }
  }

  function buildFileTree(entries) {
    const root = { name: '', fullPath: '', dirs: new Map(), files: [] }
    for (const entry of entries) {
      const parts = entry.path.split('/').filter(Boolean)
      let cur = root
      for (let i = 0; i < parts.length - 1; i++) {
        const seg = parts[i]
        const nextPath = cur.fullPath ? `${cur.fullPath}/${seg}` : seg
        if (!cur.dirs.has(seg)) {
          cur.dirs.set(seg, { name: seg, fullPath: nextPath, dirs: new Map(), files: [] })
        }
        cur = cur.dirs.get(seg)
      }
      cur.files.push({ ...entry, fileName: parts[parts.length - 1] || entry.path })
    }
    return root
  }

  function computeTreeCounts(dirNode, uncheckedSet) {
    let checked = 0
    let total = 0
    for (const f of dirNode.files) {
      total += 1
      if (!uncheckedSet.has(f.path)) checked += 1
    }
    for (const sub of dirNode.dirs.values()) {
      const counts = computeTreeCounts(sub, uncheckedSet)
      checked += counts.checked
      total += counts.total
    }
    dirNode.checkedCount = checked
    dirNode.totalCount = total
    return { checked, total }
  }

  function renderTreeRows(dirNode, depth, uncheckedSet, activeEntryPath, rows) {
    const sortedDirs = [...dirNode.dirs.values()].sort((a, b) => a.name.localeCompare(b.name))
    const sortedFiles = [...dirNode.files].sort((a, b) => a.fileName.localeCompare(b.fileName))

    for (const dir of sortedDirs) {
      const checkedCount = dir.checkedCount || 0
      const totalCount = dir.totalCount || 0
      const checkState = checkedCount === 0 ? 'none' : checkedCount === totalCount ? 'all' : 'mixed'
      const collapsed = state.collapsedDirs.has(dir.fullPath)
      const pad = 6 + depth * 16
      const treeKey = `dir:${dir.fullPath}`
      rows.push({
        key: treeKey,
        render: (tabIndex) => `
          <div class="tree-row" role="treeitem" aria-expanded="${collapsed ? 'false' : 'true'}" aria-level="${depth + 1}" aria-selected="false" tabindex="${tabIndex}" style="padding-left:${pad}px" data-dir="${escapeHtml(dir.fullPath)}" data-tree-key="${escapeHtml(treeKey)}">
            <span class="tree-chevron${collapsed ? '' : ' open'}">${ICONS.chevron}</span>
            <input class="queue-check" type="checkbox" aria-label="勾选文件夹 ${escapeHtml(dir.name)}" data-dir-check="${escapeHtml(dir.fullPath)}" data-check-state="${checkState}" ${checkState === 'all' ? 'checked' : ''} />
            ${ICONS.folder}
            <span class="tree-name tree-folder-name">${escapeHtml(dir.name)}</span>
            <span class="tree-size">${checkedCount}/${totalCount}</span>
          </div>
        `
      })
      if (!collapsed) {
        renderTreeRows(dir, depth + 1, uncheckedSet, activeEntryPath, rows)
      }
    }

    for (const file of sortedFiles) {
      const checked = !uncheckedSet.has(file.path)
      const isActive = activeEntryPath === file.path
      const active = isActive ? ' active' : ''
      const pad = 6 + depth * 16
      const icon = isImagePath(file.path)
        ? ICONS.imgSm
        : file.path.toLowerCase().endsWith('.pdf')
          ? ICONS.pdf
          : file.is_binary
            ? ICONS.binSm
            : ICONS.fileSm
      const sensitiveBadge = file.is_sensitive ? '<span class="sensitive-tag">敏感</span>' : ''
      const treeKey = `file:${file.path}`
      rows.push({
        key: treeKey,
        render: (tabIndex) => `
          <div class="tree-row${active}" role="treeitem" aria-level="${depth + 1}" aria-selected="${isActive ? 'true' : 'false'}" tabindex="${tabIndex}" style="padding-left:${pad}px" data-preview-path="${escapeHtml(file.path)}" data-tree-key="${escapeHtml(treeKey)}">
            <span class="tree-chevron-spacer"></span>
            <input class="queue-check" type="checkbox" aria-label="勾选文件 ${escapeHtml(file.fileName)}" data-file-check="${escapeHtml(file.path)}" ${checked ? 'checked' : ''} />
            ${icon}
            <span class="tree-name" title="${escapeHtml(file.path)}">${escapeHtml(file.fileName)}</span>
            ${sensitiveBadge}
            <span class="tree-size">${formatBytes(file.size)}</span>
          </div>
        `
      })
    }
  }

  const HASH_COMMENT_LANGS = new Set([
    'python',
    'py',
    'bash',
    'sh',
    'shell',
    'zsh',
    'yaml',
    'yml',
    'toml',
    'ruby',
    'rb',
    'perl',
    'r',
    'dockerfile',
    'makefile',
    'ini',
    'powershell',
    'ps1',
    'conf',
    'dotenv'
  ])

  const CODE_TOKEN_SLASH_RE =
    /(\/\/[^\n]*|\/\*[\s\S]*?\*\/)|("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`)|\b(async|await|break|case|catch|class|const|continue|default|defer|elif|else|enum|export|extends|false|finally|fn|for|from|func|function|if|impl|import|in|interface|let|loop|match|mod|mut|new|nil|none|null|package|private|protected|pub|public|return|self|static|struct|super|switch|this|throw|trait|true|try|type|typeof|undefined|unsafe|use|val|var|void|where|while|yield)\b|\b([A-Z][A-Za-z0-9_]{1,})\b|\b(\d+(?:\.\d+)?)\b/g

  const CODE_TOKEN_HASH_RE =
    /(\/\/[^\n]*|\/\*[\s\S]*?\*\/|#[^\n]*)|("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`)|\b(async|await|break|case|catch|class|const|continue|default|defer|elif|else|enum|export|extends|false|finally|fn|for|from|func|function|if|impl|import|in|interface|let|loop|match|mod|mut|new|nil|none|null|package|private|protected|pub|public|return|self|static|struct|super|switch|this|throw|trait|true|try|type|typeof|undefined|unsafe|use|val|var|void|where|while|yield)\b|\b([A-Z][A-Za-z0-9_]{1,})\b|\b(\d+(?:\.\d+)?)\b/g

  function highlightLine(line, lang) {
    const re = HASH_COMMENT_LANGS.has((lang || '').toLowerCase()) ? CODE_TOKEN_HASH_RE : CODE_TOKEN_SLASH_RE
    let out = ''
    let last = 0
    re.lastIndex = 0
    let m = re.exec(line)
    while (m) {
      if (m.index > last) out += escapeHtml(line.slice(last, m.index))
      const raw = escapeHtml(m[0])
      if (m[1]) out += `<span class="tok-com">${raw}</span>`
      else if (m[2]) out += `<span class="tok-str">${raw}</span>`
      else if (m[3]) out += `<span class="tok-kw">${raw}</span>`
      else if (m[4]) out += `<span class="tok-type">${raw}</span>`
      else if (m[5]) out += `<span class="tok-num">${raw}</span>`
      else out += raw
      last = re.lastIndex
      m = re.exec(line)
    }
    if (last < line.length) out += escapeHtml(line.slice(last))
    return out
  }

  function renderPreviewPanelHtml() {
    const p = state.activePreview
    if (!p) {
      return `
        <div id="preview-section" class="preview-section">
          <div class="empty-state" style="padding:16px">
            <div class="empty-sub">点击上方目录树中的任意文件即可实时预览代码或图片</div>
          </div>
        </div>
      `
    }

    if (p.isImage && p.imageDataUrl) {
      const dimsText = p.width && p.height ? `${p.width} × ${p.height}` : ''
      const zoomLabel = state.imageActualSize ? '适应窗口' : '100% 原图'
      return `
        <div id="preview-section" class="preview-section">
          <div class="preview-bar">
            <div class="preview-path">${ICONS.imgSm}<span>${escapeHtml(p.entryPath)}</span></div>
            <div style="display:flex;align-items:center;gap:8px;flex-shrink:0">
              <span class="tabular">${dimsText}</span>
              <button class="btn btn-outline btn-xs" id="btn-toggle-zoom" type="button">${zoomLabel}</button>
            </div>
          </div>
          <div class="image-stage">
            <img id="preview-img" class="${state.imageActualSize ? 'actual-size' : ''}" src="${p.imageDataUrl}" alt="${escapeHtml(p.entryPath)}" />
          </div>
        </div>
      `
    }

    const lines = (p.text || '').split(/\r?\n/)
    const highlightEnabled = lines.length <= 1500
    const rowsHtml = lines
      .map((line, i) => {
        const rendered = highlightEnabled && line.length <= 2000 ? highlightLine(line, p.lang) : escapeHtml(line)
        return `<tr><td class="code-ln">${i + 1}</td><td class="code-src">${rendered || ' '}</td></tr>`
      })
      .join('')
    const wrapEnabled = Boolean(state.settings?.preview_word_wrap)
    const truncHtml = p.truncated
      ? '<div class="truncated-note">预览已截断前 80 KB，完整原始文件无损保留在归档中</div>'
      : ''

    return `
      <div id="preview-section" class="preview-section">
        <div class="preview-bar">
          <div class="preview-path">${ICONS.fileSm}<span>${escapeHtml(p.entryPath)}</span></div>
          <div style="display:flex;align-items:center;gap:8px;flex-shrink:0">
            ${p.lang ? `<span class="preview-lang">${escapeHtml(p.lang)}</span>` : ''}
            <span class="tabular">${lines.length} 行</span>
            <button class="btn ${wrapEnabled ? 'btn-primary' : 'btn-outline'} btn-xs" id="btn-toggle-wrap" type="button">自动换行</button>
          </div>
        </div>
        <div class="code-scroll">
          <table class="code-table${wrapEnabled ? ' wrap-lines' : ''}"><tbody>${rowsHtml}</tbody></table>
          ${truncHtml}
        </div>
      </div>
    `
  }

  function applyIndeterminateStates() {
    el.inspectorBody.querySelectorAll('input[data-check-state="mixed"]').forEach((box) => {
      box.indeterminate = true
    })
  }

  let lastRenderedInspectorItemId = null

  function renderTreeRowsForItem(item) {
    const uncheckedSet = new Set(item.uncheckedPaths)
    const tf = state.treeFilter.trim().toLowerCase()
    const filteredEntries = tf ? item.manifest.filter((m) => m.path.toLowerCase().includes(tf)) : item.manifest
    const tree = buildFileTree(filteredEntries)
    computeTreeCounts(tree, uncheckedSet)
    const rowEntries = []
    const activeEntryPath =
      state.activePreview && state.activePreview.itemId === item.id ? state.activePreview.entryPath : ''
    renderTreeRows(tree, 0, uncheckedSet, activeEntryPath, rowEntries)

    let rovingKey = state.focusedTreeKey
    if (!rovingKey || !rowEntries.some((r) => r.key === rovingKey)) {
      const activeFileKey = activeEntryPath ? `file:${activeEntryPath}` : null
      if (activeFileKey && rowEntries.some((r) => r.key === activeFileKey)) {
        rovingKey = activeFileKey
      } else {
        rovingKey = rowEntries[0] ? rowEntries[0].key : null
      }
      state.focusedTreeKey = rovingKey
    }
    const rows = rowEntries.map((r) => r.render(r.key === rovingKey ? '0' : '-1'))
    return { rows, uncheckedSet }
  }

  function renderTreeOnly() {
    const item = selectedItem()
    const treeScroll = document.getElementById('tree-scroll')
    if (!item || !treeScroll || (item.kind !== 'archive' && item.kind !== 'code')) {
      renderInspector()
      return
    }

    const activeEl = document.activeElement
    let treeFocusInfo = null
    if (activeEl && treeScroll.contains(activeEl)) {
      const row = activeEl.closest('.tree-row')
      if (row) {
        treeFocusInfo = {
          key: row.dataset.treeKey || null,
          isCheckbox: activeEl.matches('input.queue-check')
        }
        if (treeFocusInfo.key) state.focusedTreeKey = treeFocusInfo.key
      }
    }

    const prevScrollTop = treeScroll.scrollTop
    const { rows, uncheckedSet } = renderTreeRowsForItem(item)
    treeScroll.innerHTML = rows.join('')
    treeScroll.scrollTop = prevScrollTop

    const counter = el.inspectorBody.querySelector('.tree-counter')
    if (counter) {
      const selectedCount = item.manifest.length - uncheckedSet.size
      counter.textContent = `已选 ${selectedCount}/${item.manifest.length} 文件`
    }
    const foldBtn = document.getElementById('btn-tree-fold')
    if (foldBtn) {
      foldBtn.textContent = state.collapsedDirs.size > 0 ? '全部展开' : '全部折叠'
    }
    applyIndeterminateStates()

    if (treeFocusInfo) {
      const renderedRows = [...treeScroll.querySelectorAll('.tree-row')]
      const matchedRow =
        renderedRows.find((r) => r.dataset.treeKey === treeFocusInfo.key) ||
        treeScroll.querySelector('.tree-row[tabindex="0"]') ||
        renderedRows[0]
      if (matchedRow) {
        const focusTarget =
          treeFocusInfo.isCheckbox && matchedRow.dataset.treeKey === treeFocusInfo.key
            ? matchedRow.querySelector('input.queue-check') || matchedRow
            : matchedRow
        focusTarget.focus({ preventScroll: true })
      }
    }
  }

  function renderPreviewOnly() {
    const previewEl = document.getElementById('preview-section')
    if (!previewEl) {
      renderInspector()
      return
    }
    previewEl.outerHTML = renderPreviewPanelHtml()

    const item = selectedItem()
    const treeScroll = document.getElementById('tree-scroll')
    if (item && treeScroll) {
      const activePath =
        state.activePreview && state.activePreview.itemId === item.id ? state.activePreview.entryPath : ''
      treeScroll.querySelectorAll('.tree-row[data-preview-path]').forEach((row) => {
        const isActive = row.dataset.previewPath === activePath
        row.classList.toggle('active', isActive)
        row.setAttribute('aria-selected', isActive ? 'true' : 'false')
      })
    }
  }

  function renderInspector() {
    renderTopExportAndMultipart()

    if (state.checkedIds.size > 1) {
      lastRenderedInspectorItemId = null
      const targets = state.items.filter((it) => state.checkedIds.has(it.id))
      el.inspectorBody.innerHTML = `
        <div class="item-header">
          <div class="item-header-left">
            <div class="item-title-line">
              <span class="badge">组合打包</span>
              <h2 class="item-heading">多条混合封装模式（已选 ${targets.length} 项）</h2>
            </div>
            <div class="item-subtitle">目录归档保留原始相对层级，截图/单文件自动归入 attachments/，文本笔记归入 notes/，点击顶部「合并送入 AI」一次导出</div>
          </div>
        </div>
        <div class="combo-list">
          ${targets
            .map((it) => {
              const ki = KIND_INFO[it.kind] || KIND_INFO.text
              return `
                <div class="combo-row">
                  <div style="display:flex;align-items:center;gap:8px;min-width:0">
                    <span class="badge">${ki.label}</span>
                    <strong style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${escapeHtml(it.title)}</strong>
                  </div>
                  <span class="tabular" style="font-size:12px;color:hsl(var(--muted-foreground));flex-shrink:0">${it.fileCount} 文件 · ${formatBytes(it.rawSize)}</span>
                </div>
              `
            })
            .join('')}
        </div>
      `
      return
    }

    const item = selectedItem()
    if (!item) {
      lastRenderedInspectorItemId = null
      el.inspectorBody.innerHTML = `
        <div class="empty-state">
          <div class="empty-icon-wrap">${ICONS.upload}</div>
          <div class="empty-title">准备就绪 · 快进快出</div>
          <div class="empty-sub">点击顶部「粘贴入站」(Ctrl+V) 或直接拖入文件夹/图片，然后点「复制送入 AI」(Enter) 即可一气呵成</div>
        </div>
      `
      return
    }

    const ki = KIND_INFO[item.kind] || KIND_INFO.text
    const mediaNote = item.mediaCount > 0 ? `（含 ${item.mediaCount} 媒体/非文本）` : ''
    const headerHtml = `
      <div class="item-header">
        <div class="item-header-left">
          <div class="item-title-line">
            <span class="badge">${ki.label}</span>
            <h2 class="item-heading" title="${escapeHtml(item.title)}">${escapeHtml(item.title)}</h2>
          </div>
          <div class="item-subtitle">${formatBytes(item.rawSize)} · ${item.fileCount} 文件${mediaNote} · 更新于 ${formatTime(item.updatedAt)}</div>
        </div>
        <div class="item-header-actions">
          <button class="btn btn-outline btn-sm" id="btn-copy-native" type="button" title="图片按原生位图、文本按纯文本复制给本地其他软件">
            ${ICONS.copy}
            <span>原生复制</span>
          </button>
          <button class="btn btn-outline btn-sm" id="btn-save-as" type="button" title="另存原始文件或归档到磁盘">
            ${ICONS.save}
            <span>另存为</span>
          </button>
        </div>
      </div>
    `

    if (item.kind === 'archive' || item.kind === 'code') {
      const prevTreeScroll =
        lastRenderedInspectorItemId === item.id ? document.getElementById('tree-scroll')?.scrollTop || 0 : 0
      const { rows, uncheckedSet } = renderTreeRowsForItem(item)

      const sensitiveCount = item.manifest.filter((m) => m.is_sensitive).length
      const selectedCount = item.manifest.length - uncheckedSet.size
      const hasCollapsed = state.collapsedDirs.size > 0

      el.inspectorBody.innerHTML = `
        ${headerHtml}
        <div class="split-vertical">
          <div class="tree-section">
            <div class="tree-toolbar">
              <div class="tree-toolbar-left">
                <input id="tree-search" class="tree-search" type="text" value="${escapeHtml(state.treeFilter)}" placeholder="筛选归档内路径…" autocomplete="off" spellcheck="false" />
                <button class="btn btn-outline btn-xs" id="btn-tree-all" type="button">全选</button>
                <button class="btn btn-outline btn-xs" id="btn-tree-invert" type="button">反选</button>
                <button class="btn btn-outline btn-xs" id="btn-tree-fold" type="button">${hasCollapsed ? '全部展开' : '全部折叠'}</button>
                ${sensitiveCount > 0 ? `<button class="btn btn-destructive-soft btn-xs" id="btn-tree-sensitive" type="button">排除敏感 (${sensitiveCount})</button>` : ''}
              </div>
              <div class="tree-toolbar-right">
                <span class="tree-counter">已选 ${selectedCount}/${item.manifest.length} 文件</span>
              </div>
            </div>
            <div id="tree-scroll" class="tree-scroll" role="tree" aria-label="归档文件目录树">${rows.join('')}</div>
          </div>
          ${renderPreviewPanelHtml()}
        </div>
      `
      lastRenderedInspectorItemId = item.id
      if (prevTreeScroll > 0) {
        const nextTreeScroll = document.getElementById('tree-scroll')
        if (nextTreeScroll) nextTreeScroll.scrollTop = prevTreeScroll
      }
      applyIndeterminateStates()
      return
    }

    lastRenderedInspectorItemId = item.id

    if (item.kind === 'image' || item.kind === 'text') {
      el.inspectorBody.innerHTML = `
        ${headerHtml}
        <div class="split-vertical">${renderPreviewPanelHtml()}</div>
      `
      return
    }

    el.inspectorBody.innerHTML = `
      ${headerHtml}
      <div class="file-info-card">
        <div class="file-info-kv"><span class="file-info-k">文件名</span><span>${escapeHtml(item.title)}</span></div>
        <div class="file-info-kv"><span class="file-info-k">MIME 类型</span><span>${escapeHtml(item.mime)}</span></div>
        <div class="file-info-kv"><span class="file-info-k">原始体积</span><span class="tabular">${formatBytes(item.rawSize)}</span></div>
        <div style="margin-top:4px;font-size:12px;color:hsl(var(--muted-foreground))">点击顶部「复制送入 AI」(Enter) 即可封装为无损纯文本载荷，在浏览器扩展中还原为原始文件附件。</div>
      </div>
    `
  }

  function renderAll() {
    applyTheme()
    syncControls()
    syncStatsBar()
    renderQueue()
    renderInspector()
  }

  async function requestPreview(itemId, entryPath) {
    const seq = ++state.previewRequestSeq
    try {
      const preview = await invoke('load_preview', { itemId, entryPath })
      if (seq !== state.previewRequestSeq || state.selectedId !== itemId) return
      state.activePreview = preview
      state.imageActualSize = false
      renderPreviewOnly()
    } catch (err) {
      if (seq === state.previewRequestSeq) {
        setStatus(String(err), true)
      }
    }
  }

  function requestDefaultPreviewForSelected() {
    const item = selectedItem()
    if (!item) {
      state.activePreview = null
      renderInspector()
      return
    }
    if (item.kind === 'image') {
      requestPreview(item.id, item.title)
    } else if (item.kind === 'text') {
      requestPreview(item.id, 'text')
    } else if ((item.kind === 'archive' || item.kind === 'code') && item.manifest.length > 0) {
      requestPreview(item.id, item.manifest[0].path)
    } else {
      state.activePreview = null
      renderInspector()
    }
  }

  let settingsPersistChain = Promise.resolve()

  function persistSettings(enforceRetention = false) {
    const snapshot = { ...state.settings }
    settingsPersistChain = settingsPersistChain
      .then(() => invoke('update_settings', { settings: snapshot, enforceRetention }))
      .then((snap) => {
        if (snap) applySnapshot(snap)
      })
      .catch((err) => setStatus(String(err), true))
  }

  function applySnapshot(snap, options = {}) {
    const { clearCheckedOnNew = false, toastOnSuccess = false } = options
    state.items = snap.items
    state.stats = snap.stats
    const validIds = new Set(state.items.map((i) => i.id))

    if (clearCheckedOnNew && snap.selectId) {
      // 快进快出联动：新内容入库时清空旧多选，避免误导出旧组合
      state.checkedIds.clear()
    } else {
      for (const id of [...state.checkedIds]) {
        if (!validIds.has(id)) state.checkedIds.delete(id)
      }
    }

    let selectionChanged = false
    if (snap.selectId && validIds.has(snap.selectId)) {
      const target = state.items.find((i) => i.id === snap.selectId)
      if (target) {
        const curFilter = state.settings.filter_kind
        const matchesFilter =
          curFilter === 'all' ||
          (curFilter === 'archive' && (target.kind === 'archive' || target.kind === 'code')) ||
          (curFilter === 'pinned' && target.pinned) ||
          target.kind === curFilter
        if (!matchesFilter) {
          state.settings.filter_kind = 'all'
        }
        if (state.searchQuery.trim()) {
          state.searchQuery = ''
          el.searchInput.value = ''
          el.searchClear.classList.add('hidden')
        }
      }
      state.selectedId = snap.selectId
      state.settings.selected_item_id = snap.selectId
      state.collapsedDirs.clear()
      state.focusedTreeKey = null
      state.treeFilter = ''
      selectionChanged = true
      persistSettings(false)
    } else if (!state.selectedId || !validIds.has(state.selectedId)) {
      state.selectedId = state.items[0] ? state.items[0].id : null
      state.settings.selected_item_id = state.selectedId
      state.collapsedDirs.clear()
      state.focusedTreeKey = null
      state.treeFilter = ''
      selectionChanged = true
      persistSettings(false)
    }

    if (snap.status) {
      setStatus(snap.status, Boolean(snap.isError))
      if (toastOnSuccess || snap.isError) {
        showToast(snap.status, Boolean(snap.isError))
      }
    }

    renderAll()
    if (selectionChanged) {
      const selCard = el.queueList.querySelector('.queue-card.selected')
      if (selCard) selCard.scrollIntoView({ block: 'nearest' })
      requestDefaultPreviewForSelected()
    }
  }

  const BUSY_ERROR_SENTINEL = Symbol('busy-error')

  async function runBusy(label, fn) {
    if (label) setStatus(label, false)
    setBusy(1)
    try {
      return await fn()
    } catch (err) {
      const msg = String(err)
      setStatus(msg, true)
      showToast(msg, true)
      return BUSY_ERROR_SENTINEL
    } finally {
      setBusy(-1)
    }
  }

  async function triggerIngestClipboard() {
    const snap = await runBusy('正在读取系统剪贴板…', () => invoke('ingest_clipboard'))
    if (snap && snap !== BUSY_ERROR_SENTINEL) applySnapshot(snap, { clearCheckedOnNew: true, toastOnSuccess: true })
  }

  async function triggerExport(itemIds) {
    if (!itemIds || itemIds.length === 0) return
    const res = await runBusy('正在封装并写入剪贴板…', () => invoke('export_ai', { itemIds }))
    if (!res || res === BUSY_ERROR_SENTINEL) return
    setStatus(res.status, false)
    showToast(res.status, false)
    if (res.parts.length > 1) {
      state.multipart = {
        archiveName: res.archiveName,
        parts: res.parts,
        copiedParts: new Set([0]),
        lastCopiedIdx: 0
      }
    } else {
      state.multipart = null
    }
    renderTopExportAndMultipart()
  }

  function updateUncheckedOptimistic(item, nextSet) {
    const nextArr = [...nextSet]
    item.uncheckedPaths = nextArr
    renderTreeOnly()
    invoke('set_unchecked_paths', { itemId: item.id, unchecked: nextArr }).catch((err) => setStatus(String(err), true))
  }

  function togglePinOptimistic(itemId) {
    const item = state.items.find((i) => i.id === itemId)
    if (!item) return
    const nextPinned = !item.pinned
    item.pinned = nextPinned
    state.stats.pinnedItems = Math.max(0, state.stats.pinnedItems + (nextPinned ? 1 : -1))
    state.items.sort((a, b) => Number(b.pinned) - Number(a.pinned) || b.updatedAt - a.updatedAt)
    syncStatsBar()
    renderQueue()
    invoke('set_pinned', { itemId, pinned: nextPinned }).catch((err) => setStatus(String(err), true))
  }

  function closeAddMenu() {
    el.addMenu.classList.add('hidden')
  }

  let settingsReturnFocusEl = null

  function getFocusableInDialog(container) {
    return [
      ...container.querySelectorAll(
        'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), a[href], [tabindex]:not([tabindex="-1"])'
      )
    ].filter((node) => !node.hidden && node.offsetParent !== null)
  }

  function openSettings() {
    settingsReturnFocusEl = document.activeElement instanceof HTMLElement ? document.activeElement : el.btnSettings
    el.settingsDbPath.textContent = state.dbPath
    const mode = state.settings.theme_mode
    el.setThemeMode.value = mode === 'light' || mode === 'dark' ? mode : 'system'
    el.setMaxArchive.value = String(state.settings.max_archive_mb)
    el.setChunkSize.value = String(state.settings.chunk_size_mb)
    el.setMaxItems.value = String(state.settings.max_items)
    el.setMaxTotal.value = String(state.settings.max_total_mb)
    el.setExcludeSensitive.checked = Boolean(state.settings.exclude_sensitive_by_default)
    if (!el.settingsModal.open) {
      el.settingsModal.showModal()
    }
    const focusables = getFocusableInDialog(el.settingsModal)
    const initialFocus = el.btnCloseSettings || focusables[0]
    if (initialFocus) initialFocus.focus()
  }

  function closeSettings() {
    if (el.settingsModal.open) {
      el.settingsModal.close()
    }
  }

  function syncMaximizeState(isMax) {
    el.appShell.classList.toggle('maximized', isMax)
    el.winIcMax.classList.toggle('hidden', isMax)
    el.winIcRestore.classList.toggle('hidden', !isMax)
    el.btnWinMax.title = isMax ? '向下还原' : '最大化'
  }

  function bindEvents() {
    // 自定义标题栏：空白/品牌区左键拖动窗口，双击最大化/还原
    el.topbar.addEventListener('mousedown', (ev) => {
      if (ev.button !== 0) return
      if (ev.target.closest('button, input, a, .dropdown-wrap, .quick-pair, .win-controls')) return
      if (ev.detail === 2) {
        invoke('window_toggle_maximize')
          .then((isMax) => syncMaximizeState(Boolean(isMax)))
          .catch(() => {})
      } else if (ev.detail === 1) {
        invoke('window_start_dragging').catch(() => {})
      }
    })

    el.btnWinMin.addEventListener('click', () => {
      invoke('window_minimize').catch(() => {})
    })
    el.btnWinMax.addEventListener('click', () => {
      invoke('window_toggle_maximize')
        .then((isMax) => syncMaximizeState(Boolean(isMax)))
        .catch(() => {})
    })
    el.btnWinClose.addEventListener('click', () => {
      invoke('window_close').catch(() => {})
    })

    el.btnPaste.addEventListener('click', triggerIngestClipboard)
    el.btnExportAi.addEventListener('click', () => triggerExport(activeExportIds()))

    // 添加下拉菜单
    el.btnAddMenu.addEventListener('click', (ev) => {
      ev.stopPropagation()
      el.addMenu.classList.toggle('hidden')
    })
    document.addEventListener('click', (ev) => {
      if (!ev.target.closest('.dropdown-wrap')) closeAddMenu()
    })

    el.btnFolder.addEventListener('click', async () => {
      closeAddMenu()
      const snap = await runBusy('等待选择项目文件夹…', () => invoke('pick_folder_and_ingest'))
      if (snap === BUSY_ERROR_SENTINEL) return
      if (snap) applySnapshot(snap, { clearCheckedOnNew: true, toastOnSuccess: true })
      else setStatus('已取消选择', false)
    })

    el.btnFiles.addEventListener('click', async () => {
      closeAddMenu()
      const snap = await runBusy('等待选择文件…', () => invoke('pick_files_and_ingest'))
      if (snap === BUSY_ERROR_SENTINEL) return
      if (snap) applySnapshot(snap, { clearCheckedOnNew: true, toastOnSuccess: true })
      else setStatus('已取消选择', false)
    })

    el.btnAuto.addEventListener('click', () => {
      state.settings.auto_capture = !state.settings.auto_capture
      syncControls()
      persistSettings(false)
      const msg = state.settings.auto_capture ? '已开启剪贴板自动捕获' : '已关闭剪贴板自动捕获'
      setStatus(msg, false)
      showToast(msg, false)
    })

    el.btnPinWin.addEventListener('click', () => {
      state.settings.always_on_top = !state.settings.always_on_top
      syncControls()
      persistSettings(false)
    })

    el.btnClear.addEventListener('click', async () => {
      state.multipart = null
      const snap = await runBusy('正在清空未置顶记录…', () => invoke('clear_unpinned'))
      if (snap && snap !== BUSY_ERROR_SENTINEL) applySnapshot(snap, { toastOnSuccess: true })
    })

    // 顶栏深浅主题一键切换（风格 A：从按钮中心圆形光波丝滑扩散）
    el.btnTheme.addEventListener('click', () => {
      const next = effectiveTheme() === 'dark' ? 'light' : 'dark'
      state.settings.theme_mode = next
      state.settings.dark_mode = next === 'dark'
      applyThemeWithTransition(el.btnTheme)
      persistSettings(false)
    })

    // 系统主题变化时实时响应（仅当处于跟随系统模式，柔和淡入淡出）
    systemDarkMedia.addEventListener('change', () => {
      if (!state.settings.theme_mode || state.settings.theme_mode === 'system') {
        applyThemeWithTransition(null)
      }
    })

    el.btnSettings.addEventListener('click', openSettings)
    el.btnCloseSettings.addEventListener('click', closeSettings)
    el.settingsModal.addEventListener('click', (ev) => {
      if (ev.target === el.settingsModal) closeSettings()
    })
    el.settingsModal.addEventListener('keydown', (ev) => {
      if (ev.key !== 'Tab') return
      const focusables = getFocusableInDialog(el.settingsModal)
      if (focusables.length === 0) {
        ev.preventDefault()
        return
      }
      const first = focusables[0]
      const last = focusables[focusables.length - 1]
      if (ev.shiftKey) {
        if (document.activeElement === first || !el.settingsModal.contains(document.activeElement)) {
          ev.preventDefault()
          last.focus()
        }
      } else if (document.activeElement === last || !el.settingsModal.contains(document.activeElement)) {
        ev.preventDefault()
        first.focus()
      }
    })
    el.settingsModal.addEventListener('close', () => {
      const target = settingsReturnFocusEl?.isConnected ? settingsReturnFocusEl : el.btnSettings
      settingsReturnFocusEl = null
      target.focus()
    })

    el.setThemeMode.addEventListener('change', () => {
      const val = el.setThemeMode.value
      state.settings.theme_mode = val === 'light' || val === 'dark' ? val : 'system'
      state.settings.dark_mode = effectiveTheme() === 'dark'
      applyThemeWithTransition(null)
      persistSettings(false)
    })

    const onSettingChange = (enforceRetention) => {
      const clamp = (v, min, max, fallback) => {
        const n = Number.parseInt(v, 10)
        return Number.isFinite(n) ? Math.min(max, Math.max(min, n)) : fallback
      }
      state.settings.max_archive_mb = clamp(el.setMaxArchive.value, 5, 500, 50)
      state.settings.chunk_size_mb = clamp(el.setChunkSize.value, 0, 5000, 6)
      state.settings.max_items = clamp(el.setMaxItems.value, 10, 5000, 200)
      state.settings.max_total_mb = clamp(el.setMaxTotal.value, 50, 20000, 500)
      el.setMaxArchive.value = String(state.settings.max_archive_mb)
      el.setChunkSize.value = String(state.settings.chunk_size_mb)
      el.setMaxItems.value = String(state.settings.max_items)
      el.setMaxTotal.value = String(state.settings.max_total_mb)
      state.settings.exclude_sensitive_by_default = el.setExcludeSensitive.checked
      persistSettings(enforceRetention)
    }
    el.setMaxArchive.addEventListener('change', () => onSettingChange(false))
    el.setChunkSize.addEventListener('change', () => onSettingChange(false))
    el.setMaxItems.addEventListener('change', () => onSettingChange(true))
    el.setMaxTotal.addEventListener('change', () => onSettingChange(true))
    el.setExcludeSensitive.addEventListener('change', () => onSettingChange(false))

    // 搜索与分段过滤
    el.searchInput.addEventListener('input', () => {
      state.searchQuery = el.searchInput.value
      el.searchClear.classList.toggle('hidden', !state.searchQuery)
      renderQueue()
    })
    el.searchClear.addEventListener('click', () => {
      state.searchQuery = ''
      el.searchInput.value = ''
      el.searchClear.classList.add('hidden')
      renderQueue()
    })
    el.filterPills.addEventListener('click', (ev) => {
      const btn = ev.target.closest('[data-filter]')
      if (!btn) return
      state.settings.filter_kind = btn.dataset.filter
      renderQueue()
      persistSettings(false)
    })
    el.filterPills.addEventListener('keydown', (ev) => {
      const tabs = [...el.filterPills.querySelectorAll('[role="tab"][data-filter]')]
      if (tabs.length === 0) return
      const current = ev.target.closest('[role="tab"][data-filter]')
      if (!current) return
      const curIdx = tabs.indexOf(current)
      if (curIdx < 0) return

      let nextIdx = null
      if (ev.key === 'ArrowRight') nextIdx = (curIdx + 1) % tabs.length
      else if (ev.key === 'ArrowLeft') nextIdx = (curIdx - 1 + tabs.length) % tabs.length
      else if (ev.key === 'Home') nextIdx = 0
      else if (ev.key === 'End') nextIdx = tabs.length - 1
      if (nextIdx === null) return

      ev.preventDefault()
      const nextFilter = tabs[nextIdx].dataset.filter
      state.settings.filter_kind = nextFilter
      renderQueue()
      const nextTab = [...el.filterPills.querySelectorAll('[role="tab"][data-filter]')].find(
        (b) => b.dataset.filter === nextFilter
      )
      if (nextTab) nextTab.focus()
      persistSettings(false)
    })
    el.btnClearChecked.addEventListener('click', () => {
      state.checkedIds.clear()
      renderQueue()
      renderInspector()
    })

    const selectQueueCard = (id, { focusCard = false } = {}) => {
      const cards = [...el.queueList.querySelectorAll('.queue-card')]
      const targetCard = cards.find((c) => c.dataset.itemId === id)
      if (!targetCard) return
      for (const c of cards) {
        const isMatch = c === targetCard
        c.classList.toggle('selected', isMatch)
        c.setAttribute('aria-selected', isMatch ? 'true' : 'false')
        c.setAttribute('tabindex', isMatch ? '0' : '-1')
      }
      if (focusCard) {
        targetCard.focus()
        targetCard.scrollIntoView({ block: 'nearest' })
      }
      if (state.selectedId !== id) {
        state.selectedId = id
        state.settings.selected_item_id = id
        state.collapsedDirs.clear()
        state.focusedTreeKey = null
        state.treeFilter = ''
        state.activePreview = null
        renderInspector()
        persistSettings(false)
        requestDefaultPreviewForSelected()
      }
    }

    // 左侧队列事件委托
    el.queueList.addEventListener('click', async (ev) => {
      const card = ev.target.closest('.queue-card')
      if (!card) return
      const id = card.dataset.itemId
      const actEl = ev.target.closest('[data-act]')
      const act = actEl ? actEl.dataset.act : null

      if (act === 'check') {
        if (actEl.checked) state.checkedIds.add(id)
        else state.checkedIds.delete(id)
        renderComboBanner()
        renderInspector()
        return
      }
      if (act === 'export') {
        await triggerExport([id])
        return
      }
      if (act === 'pin') {
        togglePinOptimistic(id)
        return
      }
      if (act === 'delete') {
        state.checkedIds.delete(id)
        state.multipart = null
        const snap = await runBusy('正在删除…', () => invoke('delete_item', { itemId: id }))
        if (snap && snap !== BUSY_ERROR_SENTINEL) applySnapshot(snap)
        return
      }

      selectQueueCard(id)
    })

    el.queueList.addEventListener('keydown', (ev) => {
      if (!ev.target.classList.contains('queue-card')) return
      const cards = [...el.queueList.querySelectorAll('.queue-card')]
      if (cards.length === 0) return
      const curIdx = cards.indexOf(ev.target)
      if (curIdx < 0) return

      if (ev.key === 'ArrowDown') {
        ev.preventDefault()
        const nextCard = cards[Math.min(cards.length - 1, curIdx + 1)]
        selectQueueCard(nextCard.dataset.itemId, { focusCard: true })
      } else if (ev.key === 'ArrowUp') {
        ev.preventDefault()
        const prevCard = cards[Math.max(0, curIdx - 1)]
        selectQueueCard(prevCard.dataset.itemId, { focusCard: true })
      } else if (ev.key === 'Home') {
        ev.preventDefault()
        selectQueueCard(cards[0].dataset.itemId, { focusCard: true })
      } else if (ev.key === 'End') {
        ev.preventDefault()
        selectQueueCard(cards[cards.length - 1].dataset.itemId, { focusCard: true })
      } else if (ev.key === 'Enter' || ev.key === ' ') {
        ev.preventDefault()
        selectQueueCard(ev.target.dataset.itemId, { focusCard: true })
      }
    })

    el.queueList.addEventListener('dblclick', (ev) => {
      if (ev.target.closest('[data-act]')) return
      const card = ev.target.closest('.queue-card')
      if (card) triggerExport([card.dataset.itemId])
    })

    // 右侧检查器与目录树事件委托
    el.inspectorBody.addEventListener('input', (ev) => {
      if (ev.target.id === 'tree-search') {
        state.treeFilter = ev.target.value
        renderTreeOnly()
      }
    })

    el.inspectorBody.addEventListener('click', async (ev) => {
      const item = selectedItem()

      if (ev.target.closest('#btn-copy-native') && item) {
        if (item.kind !== 'image' && item.kind !== 'text') {
          await triggerExport([item.id])
          return
        }
        const msg = await runBusy('正在按原生格式复制…', () => invoke('copy_native', { itemId: item.id }))
        if (msg && msg !== BUSY_ERROR_SENTINEL) {
          setStatus(msg, false)
          showToast(msg, false)
        }
        return
      }

      if (ev.target.closest('#btn-save-as') && item) {
        const msg = await runBusy('正在保存…', () => invoke('save_item_dialog', { itemId: item.id }))
        if (msg && msg !== BUSY_ERROR_SENTINEL) {
          setStatus(msg, false)
          showToast(msg, false)
        }
        return
      }

      if (ev.target.id === 'btn-toggle-zoom' || ev.target.id === 'preview-img') {
        state.imageActualSize = !state.imageActualSize
        renderPreviewOnly()
        return
      }

      if (ev.target.id === 'btn-toggle-wrap') {
        state.settings.preview_word_wrap = !state.settings.preview_word_wrap
        renderPreviewOnly()
        persistSettings(false)
        return
      }

      if (!item || (item.kind !== 'archive' && item.kind !== 'code')) return

      if (ev.target.id === 'btn-tree-all') {
        updateUncheckedOptimistic(item, new Set())
        return
      }
      if (ev.target.id === 'btn-tree-invert') {
        const cur = new Set(item.uncheckedPaths)
        const next = new Set()
        for (const m of item.manifest) {
          if (!cur.has(m.path)) next.add(m.path)
        }
        updateUncheckedOptimistic(item, next)
        return
      }
      if (ev.target.id === 'btn-tree-sensitive') {
        const next = new Set(item.uncheckedPaths)
        for (const m of item.manifest) {
          if (m.is_sensitive) next.add(m.path)
        }
        updateUncheckedOptimistic(item, next)
        return
      }
      if (ev.target.id === 'btn-tree-fold') {
        if (state.collapsedDirs.size > 0) {
          state.collapsedDirs.clear()
        } else {
          for (const m of item.manifest) {
            const parts = m.path.split('/')
            for (let i = 1; i < parts.length; i++) {
              state.collapsedDirs.add(parts.slice(0, i).join('/'))
            }
          }
        }
        renderTreeOnly()
        return
      }

      const dirCheck = ev.target.closest('input[data-dir-check]')
      if (dirCheck) {
        const prefix = `${dirCheck.dataset.dirCheck}/`
        const tf = state.treeFilter.trim().toLowerCase()
        const next = new Set(item.uncheckedPaths)
        for (const m of item.manifest) {
          if (m.path.startsWith(prefix) && (!tf || m.path.toLowerCase().includes(tf))) {
            if (dirCheck.checked) next.delete(m.path)
            else next.add(m.path)
          }
        }
        updateUncheckedOptimistic(item, next)
        return
      }

      const fileCheck = ev.target.closest('input[data-file-check]')
      if (fileCheck) {
        const p = fileCheck.dataset.fileCheck
        const next = new Set(item.uncheckedPaths)
        if (fileCheck.checked) next.delete(p)
        else next.add(p)
        updateUncheckedOptimistic(item, next)
        return
      }

      const dirRow = ev.target.closest('[data-dir]')
      if (dirRow) {
        const dirPath = dirRow.dataset.dir
        state.focusedTreeKey = dirRow.dataset.treeKey || `dir:${dirPath}`
        if (state.collapsedDirs.has(dirPath)) state.collapsedDirs.delete(dirPath)
        else state.collapsedDirs.add(dirPath)
        renderTreeOnly()
        return
      }

      const previewRow = ev.target.closest('[data-preview-path]')
      if (previewRow) {
        state.focusedTreeKey = previewRow.dataset.treeKey || `file:${previewRow.dataset.previewPath}`
        const treeScroll = document.getElementById('tree-scroll')
        if (treeScroll) {
          treeScroll.querySelectorAll('.tree-row').forEach((r) => {
            r.setAttribute('tabindex', r === previewRow ? '0' : '-1')
          })
        }
        requestPreview(item.id, previewRow.dataset.previewPath)
      }
    })

    el.inspectorBody.addEventListener('keydown', (ev) => {
      if (!ev.target.classList.contains('tree-row')) return
      const treeScroll = document.getElementById('tree-scroll')
      if (!treeScroll?.contains(ev.target)) return
      const item = selectedItem()
      if (!item || (item.kind !== 'archive' && item.kind !== 'code')) return

      const rows = [...treeScroll.querySelectorAll('.tree-row')]
      const curIdx = rows.indexOf(ev.target)
      if (curIdx < 0) return

      const focusTreeRow = (targetRow) => {
        if (!targetRow) return
        for (const r of rows) {
          r.setAttribute('tabindex', r === targetRow ? '0' : '-1')
        }
        state.focusedTreeKey = targetRow.dataset.treeKey || null
        targetRow.focus()
        targetRow.scrollIntoView({ block: 'nearest' })
      }

      const curLevel = Number.parseInt(ev.target.getAttribute('aria-level') || '1', 10)
      const dirPath = ev.target.dataset.dir
      const filePath = ev.target.dataset.previewPath

      if (ev.key === 'ArrowDown') {
        ev.preventDefault()
        focusTreeRow(rows[Math.min(rows.length - 1, curIdx + 1)])
      } else if (ev.key === 'ArrowUp') {
        ev.preventDefault()
        focusTreeRow(rows[Math.max(0, curIdx - 1)])
      } else if (ev.key === 'Home') {
        ev.preventDefault()
        focusTreeRow(rows[0])
      } else if (ev.key === 'End') {
        ev.preventDefault()
        focusTreeRow(rows[rows.length - 1])
      } else if (ev.key === 'ArrowRight') {
        ev.preventDefault()
        if (dirPath !== undefined) {
          if (state.collapsedDirs.has(dirPath)) {
            state.collapsedDirs.delete(dirPath)
            state.focusedTreeKey = ev.target.dataset.treeKey || `dir:${dirPath}`
            renderTreeOnly()
          } else {
            const nextRow = rows[curIdx + 1]
            const nextLevel = nextRow ? Number.parseInt(nextRow.getAttribute('aria-level') || '1', 10) : 0
            if (nextRow && nextLevel > curLevel) {
              focusTreeRow(nextRow)
            }
          }
        }
      } else if (ev.key === 'ArrowLeft') {
        ev.preventDefault()
        if (dirPath !== undefined && !state.collapsedDirs.has(dirPath)) {
          state.collapsedDirs.add(dirPath)
          state.focusedTreeKey = ev.target.dataset.treeKey || `dir:${dirPath}`
          renderTreeOnly()
        } else if (curLevel > 1) {
          for (let i = curIdx - 1; i >= 0; i--) {
            const lvl = Number.parseInt(rows[i].getAttribute('aria-level') || '1', 10)
            if (lvl === curLevel - 1) {
              focusTreeRow(rows[i])
              break
            }
          }
        }
      } else if (ev.key === 'Enter') {
        ev.preventDefault()
        if (dirPath !== undefined) {
          if (state.collapsedDirs.has(dirPath)) state.collapsedDirs.delete(dirPath)
          else state.collapsedDirs.add(dirPath)
          state.focusedTreeKey = ev.target.dataset.treeKey || `dir:${dirPath}`
          renderTreeOnly()
        } else if (filePath !== undefined) {
          state.focusedTreeKey = ev.target.dataset.treeKey || `file:${filePath}`
          requestPreview(item.id, filePath)
        }
      } else if (ev.key === ' ') {
        ev.preventDefault()
        state.focusedTreeKey = ev.target.dataset.treeKey || null
        const check = ev.target.querySelector('input.queue-check')
        if (check) {
          check.checked = !check.checked
          if (dirPath !== undefined) {
            const prefix = `${dirPath}/`
            const tf = state.treeFilter.trim().toLowerCase()
            const next = new Set(item.uncheckedPaths)
            for (const m of item.manifest) {
              if (m.path.startsWith(prefix) && (!tf || m.path.toLowerCase().includes(tf))) {
                if (check.checked) next.delete(m.path)
                else next.add(m.path)
              }
            }
            updateUncheckedOptimistic(item, next)
          } else if (filePath !== undefined) {
            const next = new Set(item.uncheckedPaths)
            if (check.checked) next.delete(filePath)
            else next.add(filePath)
            updateUncheckedOptimistic(item, next)
          }
        }
      }
    })

    // 多分片复制
    el.multipartPanel.addEventListener('click', async (ev) => {
      const btn = ev.target.closest('[data-part-idx]')
      if (!btn || !state.multipart) return
      const idx = Number.parseInt(btn.dataset.partIdx, 10)
      const text = state.multipart.parts[idx]
      if (!text) return
      const total = state.multipart.parts.length
      const msg = await runBusy(`正在复制第 ${idx + 1}/${total} 片…`, () => invoke('copy_part', { idx, total, text }))
      if (msg && msg !== BUSY_ERROR_SENTINEL) {
        state.multipart.copiedParts.add(idx)
        state.multipart.lastCopiedIdx = idx
        setStatus(msg, false)
        showToast(msg, false)
        renderTopExportAndMultipart()
      }
    })

    // 侧栏拖拽调宽（原生高清 ew-resize 光标全程锁定 + 松手自动持久化）
    let resizing = false
    let latestSidebarWidth = null
    const stopResizing = () => {
      if (!resizing) return
      resizing = false
      el.sidebarResizer.classList.remove('dragging')
      document.body.classList.remove('is-resizing-x')
      if (latestSidebarWidth !== null && state.settings) {
        state.settings.sidebar_width = latestSidebarWidth
        persistSettings(false)
      }
    }
    el.sidebarResizer.addEventListener('mousedown', (ev) => {
      resizing = true
      el.sidebarResizer.classList.add('dragging')
      document.body.classList.add('is-resizing-x')
      ev.preventDefault()
    })
    el.sidebarResizer.addEventListener('keydown', (ev) => {
      const step = ev.shiftKey ? 32 : 16
      if (ev.key === 'ArrowLeft') {
        ev.preventDefault()
        applySidebarWidth(getSidebarWidth() - step, true)
      } else if (ev.key === 'ArrowRight') {
        ev.preventDefault()
        applySidebarWidth(getSidebarWidth() + step, true)
      } else if (ev.key === 'Home') {
        ev.preventDefault()
        applySidebarWidth(SIDEBAR_MIN_WIDTH, true)
      } else if (ev.key === 'End') {
        ev.preventDefault()
        applySidebarWidth(SIDEBAR_MAX_WIDTH, true)
      }
    })
    window.addEventListener('mousemove', (ev) => {
      if (!resizing) return
      latestSidebarWidth = applySidebarWidth(ev.clientX, false)
    })
    window.addEventListener('mouseup', stopResizing)
    window.addEventListener('blur', stopResizing)

    // 全局键盘快捷键
    window.addEventListener('keydown', (ev) => {
      if (ev.key === 'Escape') {
        closeAddMenu()
        if (isSettingsOpen()) {
          ev.preventDefault()
          closeSettings()
          return
        }
        if (state.checkedIds.size > 0) {
          state.checkedIds.clear()
          renderQueue()
          renderInspector()
        }
        return
      }

      const active = document.activeElement
      const tag = active ? active.tagName : ''
      const inInput = tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT'
      if (inInput) return

      if ((ev.ctrlKey || ev.metaKey) && ev.key.toLowerCase() === 'v') {
        ev.preventDefault()
        triggerIngestClipboard()
      } else if (ev.key === 'Enter' && !ev.defaultPrevented && !isSettingsOpen() && !isInteractiveForEnter(active)) {
        const ids = activeExportIds()
        if (ids.length > 0) {
          ev.preventDefault()
          triggerExport(ids)
        }
      }
    })
  }

  async function init() {
    bindEvents()

    await listen('window-maximized', (event) => {
      syncMaximizeState(Boolean(event.payload))
    })
    await listen('drag-state', (event) => {
      el.dropOverlay.classList.toggle('hidden', !event.payload)
    })
    await listen('state-updated', (event) => {
      applySnapshot(event.payload, { clearCheckedOnNew: true, toastOnSuccess: true })
    })
    await listen('status-error', (event) => {
      const msg = String(event.payload)
      setStatus(msg, true)
      showToast(msg, true)
    })

    try {
      const data = await invoke('bootstrap')
      state.items = data.items
      state.stats = data.stats
      state.settings = data.settings
      state.dbPath = data.dbPath

      if (typeof state.settings.sidebar_width === 'number' && Number.isFinite(state.settings.sidebar_width)) {
        applySidebarWidth(state.settings.sidebar_width, false)
      } else {
        applySidebarWidth(SIDEBAR_DEFAULT_WIDTH, false)
      }

      const validIds = new Set(state.items.map((i) => i.id))
      if (state.settings.selected_item_id && validIds.has(state.settings.selected_item_id)) {
        state.selectedId = state.settings.selected_item_id
      } else {
        state.selectedId = state.items[0] ? state.items[0].id : null
      }

      renderAll()
      invoke('window_is_maximized')
        .then((isMax) => syncMaximizeState(Boolean(isMax)))
        .catch(() => {})
      requestAnimationFrame(() => {
        invoke('show_main_window').catch(() => {})
      })
      requestDefaultPreviewForSelected()
    } catch (err) {
      setStatus(`初始化失败: ${err}`, true)
      invoke('show_main_window').catch(() => {})
    }
  }

  init()
})()
