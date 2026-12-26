;(() => {
  const tauri = window.__TAURI__
  const invoke = tauri.core.invoke
  const listen = tauri.event.listen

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
      '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24" style="color:var(--cyan)"><path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z" /></svg>',
    chevron: '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><path d="m9 18 6-6-6-6" /></svg>',
    pdf: '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24" style="color:#f87171"><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z" /><path d="M14 2v4a2 2 0 0 0 2 2h4" /></svg>',
    fileSm:
      '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24" style="color:var(--text-muted)"><path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z" /><path d="M14 2v4a2 2 0 0 0 2 2h4" /></svg>',
    imgSm:
      '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24" style="color:var(--warning)"><rect width="18" height="18" x="3" y="3" rx="2" ry="2" /><circle cx="9" cy="9" r="2" /><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21" /></svg>',
    binSm:
      '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24" style="color:var(--purple)"><path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z" /></svg>',
    upload:
      '<svg class="ic" aria-hidden="true" viewBox="0 0 24 24"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" /><polyline points="17 8 12 3 7 8" /><line x1="12" x2="12" y1="3" y2="15" /></svg>'
  }

  const KIND_INFO = {
    archive: { label: '归档', cls: 'kind-archive', icon: ICONS.archive },
    code: { label: '代码', cls: 'kind-code', icon: ICONS.code },
    image: { label: '图片', cls: 'kind-image', icon: ICONS.image },
    file: { label: '文件', cls: 'kind-file', icon: ICONS.file },
    text: { label: '文本', cls: 'kind-text', icon: ICONS.text }
  }

  const FILTERS = [
    ['all', '全部'],
    ['archive', '归档/代码'],
    ['image', '图片'],
    ['file', '文件'],
    ['text', '文本'],
    ['pinned', '置顶']
  ]

  const state = {
    items: [],
    stats: { totalItems: 0, pinnedItems: 0, totalRawBytes: 0, totalStoredBytes: 0 },
    settings: {
      dark_mode: true,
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
    activePreview: null,
    previewRequestSeq: 0,
    imageActualSize: false,
    multipart: null,
    busyCount: 0,
    statusText: '就绪 · 按 Ctrl+V 粘贴或直接拖入项目文件夹 / 图片 / 文件',
    statusIsError: false
  }

  const el = {
    btnPaste: document.getElementById('btn-paste'),
    btnFolder: document.getElementById('btn-folder'),
    btnFiles: document.getElementById('btn-files'),
    btnAuto: document.getElementById('btn-auto'),
    autoLabel: document.getElementById('auto-label'),
    btnPinWin: document.getElementById('btn-pin-win'),
    pinWinLabel: document.getElementById('pin-win-label'),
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
    btnExportAi: document.getElementById('btn-export-ai'),
    exportBtnLabel: document.getElementById('export-btn-label'),
    btnCopyNative: document.getElementById('btn-copy-native'),
    btnSaveAs: document.getElementById('btn-save-as'),
    busySpinner: document.getElementById('busy-spinner'),
    statusText: document.getElementById('status-text'),
    statusStats: document.getElementById('status-stats'),
    dropOverlay: document.getElementById('drop-overlay'),
    settingsModal: document.getElementById('settings-modal'),
    btnCloseSettings: document.getElementById('btn-close-settings'),
    settingsDbPath: document.getElementById('settings-db-path'),
    setMaxArchive: document.getElementById('set-max-archive'),
    setChunkSize: document.getElementById('set-chunk-size'),
    setMaxItems: document.getElementById('set-max-items'),
    setMaxTotal: document.getElementById('set-max-total'),
    setExcludeSensitive: document.getElementById('set-exclude-sensitive')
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
    state.statusText = text
    state.statusIsError = isError
    el.statusText.textContent = text
    el.statusText.classList.toggle('error', isError)
  }

  function setBusy(delta) {
    state.busyCount = Math.max(0, state.busyCount + delta)
    el.busySpinner.classList.toggle('hidden', state.busyCount === 0)
  }

  function applyTheme() {
    const dark = state.settings.dark_mode
    document.documentElement.dataset.theme = dark ? 'dark' : 'light'
    el.themeSun.classList.toggle('hidden', !dark)
    el.themeMoon.classList.toggle('hidden', dark)
  }

  function syncTopbarControls() {
    el.btnAuto.classList.toggle('active', state.settings.auto_capture)
    el.autoLabel.textContent = state.settings.auto_capture ? '自动捕获: 开' : '自动捕获'
    el.btnPinWin.classList.toggle('active', state.settings.always_on_top)
    el.pinWinLabel.textContent = state.settings.always_on_top ? '已置顶' : '置顶'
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
    const html = FILTERS.map(([key, label]) => {
      const active = state.settings.filter_kind === key ? ' active' : ''
      const cnt = countForFilter(key)
      return `<button class="pill${active}" type="button" data-filter="${key}">${label}<span class="pill-cnt">${cnt}</span></button>`
    }).join('')
    el.filterPills.innerHTML = html
  }

  function renderComboBanner() {
    const n = state.checkedIds.size
    el.comboBanner.classList.toggle('hidden', n === 0)
    if (n > 0) {
      el.comboCountText.textContent = `已勾选 ${n} 项组合打包`
    }
  }

  function renderQueue() {
    renderFilterPills()
    renderComboBanner()
    const list = getFilteredItems()
    if (list.length === 0) {
      el.queueList.innerHTML = `
        <div class="empty-state">
          <div class="empty-icon-wrap">${ICONS.upload}</div>
          <div class="empty-title">中转队列为空</div>
          <div class="empty-sub">把项目文件夹、图片或 PDF 拖进窗口，或直接按 Ctrl+V 瞬时入库</div>
        </div>
      `
      return
    }

    el.queueList.innerHTML = list
      .map((item) => {
        const ki = KIND_INFO[item.kind] || KIND_INFO.text
        const isSelected = item.id === state.selectedId
        const isChecked = state.checkedIds.has(item.id)
        const mediaVisual = item.thumbDataUrl
          ? `<img class="queue-thumb" src="${item.thumbDataUrl}" alt="" />`
          : `<div class="queue-kind-icon ${ki.cls}">${ki.icon}</div>`
        const subMeta = `${item.fileCount > 1 ? `${item.fileCount} 文件` : escapeHtml(item.mime)} · ${formatBytes(item.rawSize)} · ${formatTime(item.updatedAt)}`
        return `
          <div class="queue-card${isSelected ? ' selected' : ''}" data-item-id="${escapeHtml(item.id)}">
            <input class="queue-check" type="checkbox" data-act="check" ${isChecked ? 'checked' : ''} />
            ${mediaVisual}
            <div class="queue-main">
              <div class="queue-title-row">
                <span class="queue-title" title="${escapeHtml(item.title)}">${escapeHtml(item.title)}</span>
              </div>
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
  }

  function renderOutboundDock() {
    const ids = activeExportIds()
    const isCombo = state.checkedIds.size > 1
    const sel = selectedItem()

    el.btnExportAi.disabled = ids.length === 0
    el.exportBtnLabel.textContent = isCombo ? `合并 ${ids.length} 项并复制送入 AI` : '复制送入 AI（纯文本载荷）'

    el.btnCopyNative.classList.toggle('hidden', !sel)
    el.btnSaveAs.classList.toggle('hidden', !sel)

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
      <button class="btn btn-accent" style="height:24px;padding:0 9px;font-size:11.5px" type="button" data-part-idx="${nextIdx}">复制下一片 (${nextIdx + 1}/${total})</button>
    `
  }

  // 将扁平路径构建成可折叠嵌套目录树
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

  function collectSubtreePaths(dirNode, out = []) {
    for (const f of dirNode.files) out.push(f.path)
    for (const sub of dirNode.dirs.values()) collectSubtreePaths(sub, out)
    return out
  }

  function renderTreeRows(dirNode, depth, uncheckedSet, activeEntryPath, rows) {
    const sortedDirs = [...dirNode.dirs.values()].sort((a, b) => a.name.localeCompare(b.name))
    const sortedFiles = [...dirNode.files].sort((a, b) => a.fileName.localeCompare(b.fileName))

    for (const dir of sortedDirs) {
      const allPaths = collectSubtreePaths(dir)
      const checkedCount = allPaths.filter((p) => !uncheckedSet.has(p)).length
      const checkState = checkedCount === 0 ? 'none' : checkedCount === allPaths.length ? 'all' : 'mixed'
      const collapsed = state.collapsedDirs.has(dir.fullPath)
      const pad = 6 + depth * 16
      rows.push(`
        <div class="tree-row" style="padding-left:${pad}px" data-dir="${escapeHtml(dir.fullPath)}">
          <span class="tree-chevron${collapsed ? '' : ' open'}" data-toggle-dir="${escapeHtml(dir.fullPath)}">${ICONS.chevron}</span>
          <input class="queue-check tree-dir-check" type="checkbox" data-dir-check="${escapeHtml(dir.fullPath)}" data-check-state="${checkState}" ${checkState === 'all' ? 'checked' : ''} />
          ${ICONS.folder}
          <span class="tree-name tree-folder-name">${escapeHtml(dir.name)}</span>
          <span class="tree-size">${checkedCount}/${allPaths.length}</span>
        </div>
      `)
      if (!collapsed) {
        renderTreeRows(dir, depth + 1, uncheckedSet, activeEntryPath, rows)
      }
    }

    for (const file of sortedFiles) {
      const checked = !uncheckedSet.has(file.path)
      const active = activeEntryPath === file.path ? ' active' : ''
      const pad = 6 + depth * 16
      const icon = isImagePath(file.path)
        ? ICONS.imgSm
        : file.path.toLowerCase().endsWith('.pdf')
          ? ICONS.pdf
          : file.is_binary
            ? ICONS.binSm
            : ICONS.fileSm
      const sensitiveBadge = file.is_sensitive ? '<span class="sensitive-tag">敏感</span>' : ''
      rows.push(`
        <div class="tree-row${active}" style="padding-left:${pad}px" data-preview-path="${escapeHtml(file.path)}">
          <span class="tree-chevron-spacer"></span>
          <input class="queue-check" type="checkbox" data-file-check="${escapeHtml(file.path)}" ${checked ? 'checked' : ''} />
          ${icon}
          <span class="tree-name" title="${escapeHtml(file.path)}">${escapeHtml(file.fileName)}</span>
          ${sensitiveBadge}
          <span class="tree-size">${formatBytes(file.size)}</span>
        </div>
      `)
    }
  }

  // 极速轻量单遍词法语法高亮（零重型库，不破坏 HTML 转义）
  const CODE_TOKEN_RE =
    /(\/\/[^\n]*|\/\*[\s\S]*?\*\/|#[^\n]*)|("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`)|\b(async|await|break|case|catch|class|const|continue|default|defer|elif|else|enum|export|extends|false|finally|fn|for|from|func|function|if|impl|import|in|interface|let|loop|match|mod|mut|new|nil|none|null|package|private|protected|pub|public|return|self|static|struct|super|switch|this|throw|trait|true|try|type|typeof|undefined|unsafe|use|val|var|void|where|while|yield)\b|\b([A-Z][A-Za-z0-9_]{1,})\b|\b(\d+(?:\.\d+)?)\b/g

  function highlightLine(line) {
    let out = ''
    let last = 0
    CODE_TOKEN_RE.lastIndex = 0
    let m = CODE_TOKEN_RE.exec(line)
    while (m) {
      if (m.index > last) {
        out += escapeHtml(line.slice(last, m.index))
      }
      const raw = escapeHtml(m[0])
      if (m[1]) out += `<span class="tok-com">${raw}</span>`
      else if (m[2]) out += `<span class="tok-str">${raw}</span>`
      else if (m[3]) out += `<span class="tok-kw">${raw}</span>`
      else if (m[4]) out += `<span class="tok-type">${raw}</span>`
      else if (m[5]) out += `<span class="tok-num">${raw}</span>`
      else out += raw
      last = CODE_TOKEN_RE.lastIndex
      m = CODE_TOKEN_RE.exec(line)
    }
    if (last < line.length) out += escapeHtml(line.slice(last))
    return out
  }

  function renderPreviewPanelHtml() {
    const p = state.activePreview
    if (!p) {
      return `
        <div class="preview-section">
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
        <div class="preview-section">
          <div class="preview-bar">
            <div class="preview-path">${ICONS.imgSm}<span>${escapeHtml(p.entryPath)}</span></div>
            <div style="display:flex;align-items:center;gap:8px;flex-shrink:0">
              <span>${dimsText}</span>
              <button class="btn btn-sm" id="btn-toggle-zoom" type="button">${zoomLabel}</button>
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
        const rendered = highlightEnabled ? highlightLine(line) : escapeHtml(line)
        return `<tr><td class="code-ln">${i + 1}</td><td class="code-src">${rendered || ' '}</td></tr>`
      })
      .join('')
    const truncHtml = p.truncated
      ? '<div class="truncated-note">预览已截断前 80 KB，完整原始文件无损保留在归档中</div>'
      : ''

    return `
      <div class="preview-section">
        <div class="preview-bar">
          <div class="preview-path">${ICONS.fileSm}<span>${escapeHtml(p.entryPath)}</span></div>
          <div style="display:flex;align-items:center;gap:8px;flex-shrink:0">
            ${p.lang ? `<span class="preview-lang">${escapeHtml(p.lang)}</span>` : ''}
            <span>${lines.length} 行</span>
          </div>
        </div>
        <div class="code-scroll">
          <table class="code-table"><tbody>${rowsHtml}</tbody></table>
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

  function renderInspector() {
    renderOutboundDock()

    if (state.checkedIds.size > 1) {
      const targets = state.items.filter((it) => state.checkedIds.has(it.id))
      el.inspectorBody.innerHTML = `
        <div class="item-header">
          <div class="item-header-left">
            <div class="item-title-line">
              <span class="badge kind-archive">组合打包</span>
              <h2 class="item-heading">多条混合封装模式（已选 ${targets.length} 项）</h2>
            </div>
            <div class="item-subtitle">目录归档保留原始相对层级，截图/单文件自动归入 attachments/，文本笔记归入 notes/，一次送入 AI</div>
          </div>
        </div>
        <div class="combo-list">
          ${targets
            .map((it) => {
              const ki = KIND_INFO[it.kind] || KIND_INFO.text
              return `
                <div class="combo-row">
                  <div style="display:flex;align-items:center;gap:8px;min-width:0">
                    <span class="badge ${ki.cls}">${ki.label}</span>
                    <strong style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${escapeHtml(it.title)}</strong>
                  </div>
                  <span style="font-size:12px;color:var(--text-muted);flex-shrink:0">${it.fileCount} 文件 · ${formatBytes(it.rawSize)}</span>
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
      el.inspectorBody.innerHTML = `
        <div class="empty-state">
          <div class="empty-icon-wrap">${ICONS.upload}</div>
          <div class="empty-title">准备就绪</div>
          <div class="empty-sub">直接把项目文件夹、截图或 PDF 拖进窗口，或按 Ctrl+V 读取剪贴板即可毫秒级入库</div>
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
            <span class="badge ${ki.cls}">${ki.label}</span>
            <h2 class="item-heading" title="${escapeHtml(item.title)}">${escapeHtml(item.title)}</h2>
          </div>
          <div class="item-subtitle">${formatBytes(item.rawSize)} · ${item.fileCount} 文件${mediaNote} · 更新于 ${formatTime(item.updatedAt)}</div>
        </div>
      </div>
    `

    if (item.kind === 'archive' || item.kind === 'code') {
      const uncheckedSet = new Set(item.uncheckedPaths)
      const tf = state.treeFilter.trim().toLowerCase()
      const filteredEntries = tf ? item.manifest.filter((m) => m.path.toLowerCase().includes(tf)) : item.manifest
      const tree = buildFileTree(filteredEntries)
      const rows = []
      const activeEntryPath =
        state.activePreview && state.activePreview.itemId === item.id ? state.activePreview.entryPath : ''
      renderTreeRows(tree, 0, uncheckedSet, activeEntryPath, rows)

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
                <button class="btn btn-sm" id="btn-tree-all" type="button">全选</button>
                <button class="btn btn-sm" id="btn-tree-invert" type="button">反选</button>
                <button class="btn btn-sm" id="btn-tree-fold" type="button">${hasCollapsed ? '全部展开' : '全部折叠'}</button>
                ${sensitiveCount > 0 ? `<button class="btn btn-sm btn-sm-danger" id="btn-tree-sensitive" type="button">排除敏感 (${sensitiveCount})</button>` : ''}
              </div>
              <div class="tree-toolbar-right">
                <span class="tree-counter">已选 ${selectedCount}/${item.manifest.length} 文件</span>
              </div>
            </div>
            <div id="tree-scroll" class="tree-scroll">${rows.join('')}</div>
          </div>
          ${renderPreviewPanelHtml()}
        </div>
      `
      applyIndeterminateStates()
      return
    }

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
        <div class="file-info-kv"><span class="file-info-k">原始体积</span><span>${formatBytes(item.rawSize)}</span></div>
        <div style="margin-top:6px;font-size:12px;color:var(--text-muted)">点击下方「复制送入 AI」即可封装为无损纯文本载荷，在浏览器扩展中还原为原始文件附件。</div>
      </div>
    `
  }

  function renderAll() {
    applyTheme()
    syncTopbarControls()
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
      renderInspector()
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

  function persistSettings(enforceRetention = false) {
    invoke('update_settings', { settings: state.settings, enforceRetention })
      .then((snap) => {
        if (snap) applySnapshot(snap)
      })
      .catch((err) => setStatus(String(err), true))
  }

  function applySnapshot(snap) {
    state.items = snap.items
    state.stats = snap.stats
    const validIds = new Set(state.items.map((i) => i.id))
    for (const id of [...state.checkedIds]) {
      if (!validIds.has(id)) state.checkedIds.delete(id)
    }

    let selectionChanged = false
    if (snap.selectId && validIds.has(snap.selectId)) {
      state.selectedId = snap.selectId
      state.settings.selected_item_id = snap.selectId
      state.collapsedDirs.clear()
      state.treeFilter = ''
      selectionChanged = true
      persistSettings(false)
    } else if (!state.selectedId || !validIds.has(state.selectedId)) {
      state.selectedId = state.items[0] ? state.items[0].id : null
      state.collapsedDirs.clear()
      state.treeFilter = ''
      selectionChanged = true
    }

    if (snap.status) {
      setStatus(snap.status, Boolean(snap.isError))
    }

    renderAll()
    if (selectionChanged) {
      requestDefaultPreviewForSelected()
    }
  }

  async function runBusy(label, fn) {
    if (label) setStatus(label, false)
    setBusy(1)
    try {
      return await fn()
    } catch (err) {
      setStatus(String(err), true)
      return null
    } finally {
      setBusy(-1)
    }
  }

  async function triggerIngestClipboard() {
    const snap = await runBusy('正在读取系统剪贴板…', () => invoke('ingest_clipboard'))
    if (snap) applySnapshot(snap)
  }

  async function triggerExport(itemIds) {
    if (!itemIds || itemIds.length === 0) return
    const res = await runBusy('正在封装并写入剪贴板…', () => invoke('export_ai', { itemIds }))
    if (!res) return
    setStatus(res.status, false)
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
    renderOutboundDock()
  }

  function updateUncheckedOptimistic(item, nextSet) {
    const nextArr = [...nextSet]
    item.uncheckedPaths = nextArr
    renderInspector()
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

  function openSettings() {
    el.settingsDbPath.textContent = state.dbPath
    el.setMaxArchive.value = String(state.settings.max_archive_mb)
    el.setChunkSize.value = String(state.settings.chunk_size_mb)
    el.setMaxItems.value = String(state.settings.max_items)
    el.setMaxTotal.value = String(state.settings.max_total_mb)
    el.setExcludeSensitive.checked = Boolean(state.settings.exclude_sensitive_by_default)
    el.settingsModal.classList.remove('hidden')
  }

  function closeSettings() {
    el.settingsModal.classList.add('hidden')
  }

  function bindEvents() {
    el.btnPaste.addEventListener('click', triggerIngestClipboard)

    el.btnFolder.addEventListener('click', async () => {
      const snap = await runBusy('等待选择文件夹…', () => invoke('pick_folder_and_ingest'))
      if (snap) applySnapshot(snap)
      else setStatus('已取消选择', false)
    })

    el.btnFiles.addEventListener('click', async () => {
      const snap = await runBusy('等待选择文件…', () => invoke('pick_files_and_ingest'))
      if (snap) applySnapshot(snap)
      else setStatus('已取消选择', false)
    })

    el.btnAuto.addEventListener('click', () => {
      state.settings.auto_capture = !state.settings.auto_capture
      syncTopbarControls()
      persistSettings(false)
      setStatus(state.settings.auto_capture ? '已开启剪贴板自动捕获' : '已关闭剪贴板自动捕获', false)
    })

    el.btnPinWin.addEventListener('click', () => {
      state.settings.always_on_top = !state.settings.always_on_top
      syncTopbarControls()
      persistSettings(false)
    })

    el.btnClear.addEventListener('click', async () => {
      const snap = await runBusy('正在清空未置顶记录…', () => invoke('clear_unpinned'))
      if (snap) applySnapshot(snap)
    })

    el.btnTheme.addEventListener('click', () => {
      state.settings.dark_mode = !state.settings.dark_mode
      applyTheme()
      persistSettings(false)
    })

    el.btnSettings.addEventListener('click', openSettings)
    el.btnCloseSettings.addEventListener('click', closeSettings)
    el.settingsModal.addEventListener('click', (ev) => {
      if (ev.target === el.settingsModal) closeSettings()
    })

    const onSettingChange = (enforceRetention) => {
      const clamp = (v, min, max, fallback) => {
        const n = Number.parseInt(v, 10)
        return Number.isFinite(n) ? Math.min(max, Math.max(min, n)) : fallback
      }
      state.settings.max_archive_mb = clamp(el.setMaxArchive.value, 5, 200, 50)
      state.settings.chunk_size_mb = clamp(el.setChunkSize.value, 1, 32, 6)
      state.settings.max_items = clamp(el.setMaxItems.value, 20, 2000, 200)
      state.settings.max_total_mb = clamp(el.setMaxTotal.value, 50, 5000, 500)
      state.settings.exclude_sensitive_by_default = el.setExcludeSensitive.checked
      persistSettings(enforceRetention)
    }
    el.setMaxArchive.addEventListener('change', () => onSettingChange(false))
    el.setChunkSize.addEventListener('change', () => onSettingChange(false))
    el.setMaxItems.addEventListener('change', () => onSettingChange(true))
    el.setMaxTotal.addEventListener('change', () => onSettingChange(true))
    el.setExcludeSensitive.addEventListener('change', () => onSettingChange(false))

    // 搜索与过滤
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
    el.btnClearChecked.addEventListener('click', () => {
      state.checkedIds.clear()
      renderQueue()
      renderInspector()
    })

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
        const snap = await runBusy('正在删除…', () => invoke('delete_item', { itemId: id }))
        if (snap) applySnapshot(snap)
        return
      }

      if (state.selectedId !== id) {
        state.selectedId = id
        state.settings.selected_item_id = id
        state.collapsedDirs.clear()
        state.treeFilter = ''
        state.activePreview = null
        renderQueue()
        renderInspector()
        persistSettings(false)
        requestDefaultPreviewForSelected()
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
        const cursor = ev.target.selectionStart
        state.treeFilter = ev.target.value
        renderInspector()
        const nextInput = document.getElementById('tree-search')
        if (nextInput) {
          nextInput.focus()
          nextInput.setSelectionRange(cursor, cursor)
        }
      }
    })

    el.inspectorBody.addEventListener('click', (ev) => {
      const item = selectedItem()

      if (ev.target.id === 'btn-toggle-zoom' || ev.target.id === 'preview-img') {
        state.imageActualSize = !state.imageActualSize
        renderInspector()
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
        renderInspector()
        return
      }

      const dirCheck = ev.target.closest('input[data-dir-check]')
      if (dirCheck) {
        const prefix = `${dirCheck.dataset.dirCheck}/`
        const next = new Set(item.uncheckedPaths)
        for (const m of item.manifest) {
          if (m.path.startsWith(prefix)) {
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
        if (state.collapsedDirs.has(dirPath)) state.collapsedDirs.delete(dirPath)
        else state.collapsedDirs.add(dirPath)
        renderInspector()
        return
      }

      const previewRow = ev.target.closest('[data-preview-path]')
      if (previewRow) {
        requestPreview(item.id, previewRow.dataset.previewPath)
      }
    })

    // 出站动作与多分片复制
    el.btnExportAi.addEventListener('click', () => triggerExport(activeExportIds()))

    el.btnCopyNative.addEventListener('click', async () => {
      const sel = selectedItem()
      if (!sel) return
      const msg = await runBusy('正在按原生格式复制…', () => invoke('copy_native', { itemId: sel.id }))
      if (msg) setStatus(msg, false)
    })

    el.btnSaveAs.addEventListener('click', async () => {
      const sel = selectedItem()
      if (!sel) return
      const msg = await runBusy('正在保存…', () => invoke('save_item_dialog', { itemId: sel.id }))
      if (msg) setStatus(msg, false)
    })

    el.multipartPanel.addEventListener('click', async (ev) => {
      const btn = ev.target.closest('[data-part-idx]')
      if (!btn || !state.multipart) return
      const idx = Number.parseInt(btn.dataset.partIdx, 10)
      const text = state.multipart.parts[idx]
      if (!text) return
      const total = state.multipart.parts.length
      const msg = await runBusy(`正在复制第 ${idx + 1}/${total} 片…`, () => invoke('copy_part', { idx, total, text }))
      if (msg) {
        state.multipart.copiedParts.add(idx)
        state.multipart.lastCopiedIdx = idx
        setStatus(msg, false)
        renderOutboundDock()
      }
    })

    // 侧栏拖拽调宽
    let resizing = false
    el.sidebarResizer.addEventListener('mousedown', (ev) => {
      resizing = true
      el.sidebarResizer.classList.add('dragging')
      ev.preventDefault()
    })
    window.addEventListener('mousemove', (ev) => {
      if (!resizing) return
      const w = Math.min(500, Math.max(250, ev.clientX))
      el.sidebar.style.width = `${w}px`
    })
    window.addEventListener('mouseup', () => {
      if (!resizing) return
      resizing = false
      el.sidebarResizer.classList.remove('dragging')
    })

    // 全局键盘快捷键
    window.addEventListener('keydown', (ev) => {
      if (ev.key === 'Escape') {
        if (!el.settingsModal.classList.contains('hidden')) {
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

      const tag = document.activeElement ? document.activeElement.tagName : ''
      const inInput = tag === 'INPUT' || tag === 'TEXTAREA'
      if (inInput) return

      if ((ev.ctrlKey || ev.metaKey) && ev.key.toLowerCase() === 'v') {
        ev.preventDefault()
        triggerIngestClipboard()
      } else if (ev.key === 'Enter' && el.settingsModal.classList.contains('hidden')) {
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

    await listen('drag-state', (event) => {
      el.dropOverlay.classList.toggle('hidden', !event.payload)
    })
    await listen('state-updated', (event) => {
      applySnapshot(event.payload)
    })
    await listen('status-error', (event) => {
      setStatus(String(event.payload), true)
    })

    try {
      const data = await invoke('bootstrap')
      state.items = data.items
      state.stats = data.stats
      state.settings = data.settings
      state.dbPath = data.dbPath

      const validIds = new Set(state.items.map((i) => i.id))
      if (state.settings.selected_item_id && validIds.has(state.settings.selected_item_id)) {
        state.selectedId = state.settings.selected_item_id
      } else {
        state.selectedId = state.items[0] ? state.items[0].id : null
      }

      renderAll()
      // 首帧 DOM 绘制完成后再显现窗口，彻底零白屏闪烁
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
