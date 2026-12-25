import { lastVisibleMatching, type SiteAdapter } from './types'

const WORKBUDDY_EDITOR_SELECTORS = [
  'div.cr-input-editor-host [contenteditable="true"]',
  'div[class*="editableInput" i][contenteditable="true"]',
  'div.ProseMirror[contenteditable="true"]',
  'div.tiptap[contenteditable="true"]',
  'div[contenteditable="true"][role="textbox"]',
  'div[contenteditable="true"][data-placeholder]',
  'div[contenteditable="true"]',
  'textarea[data-testid*="prompt"]',
  'textarea[data-testid*="chat"]',
  'textarea[placeholder]',
  'form textarea',
  'main textarea',
  'textarea'
]

const WORKBUDDY_EXCLUDE = 'dialog, [role="dialog"], [role="search"], nav, aside'

function workbuddyScope(editor: HTMLElement | null): HTMLElement | null {
  if (!editor) return null
  return (
    (editor.closest('.cr-input-box') as HTMLElement | null) ||
    (editor.closest('.cr-input-container') as HTMLElement | null) ||
    (editor.closest('.cr-input-editor-host') as HTMLElement | null) ||
    (editor.closest('form') as HTMLElement | null) ||
    (editor.closest('[class*="composer" i]') as HTMLElement | null) ||
    (editor.closest('[class*="input-box" i]') as HTMLElement | null) ||
    (editor.closest('[class*="chat-input" i]') as HTMLElement | null) ||
    (editor.closest('[class*="prompt" i]') as HTMLElement | null) ||
    editor.parentElement
  )
}

export const workbuddyCnAdapter: SiteAdapter = {
  id: 'workbuddy-cn',
  displayName: 'WorkBuddy 国内站',
  matchesHost: (host) => host === 'workbuddy.cn' || host.endsWith('.workbuddy.cn'),
  defaultOrder: ['paste', 'input', 'drop'],
  findEditor: (doc = document) => lastVisibleMatching(WORKBUDDY_EDITOR_SELECTORS, WORKBUDDY_EXCLUDE, doc),
  findDropTarget: (editor) => workbuddyScope(editor) || editor,
  findUploadScope: (editor, doc = document) => workbuddyScope(editor) || doc.body,
  allowAttachmentSignalsInsideEditor: true,
  attachmentPreviewSelectors: [
    '[class*="fileTag" i]',
    '[class*="inlineTag" i]',
    '.cr-input-editor-host [contenteditable="false"]',
    '[class*="attachment" i]',
    '[class*="file-item" i]',
    '[class*="file-card" i]',
    '[class*="file-chip" i]',
    '[data-testid*="file"]',
    '[data-testid*="attachment"]'
  ],
  progressSelectors: ['[role="progressbar"]', '[class*="loading" i]', '[class*="progress" i]']
}

export const workbuddyGlobalAdapter: SiteAdapter = {
  id: 'workbuddy-ai',
  displayName: 'WorkBuddy 国际站',
  matchesHost: (host) => host === 'workbuddy.ai' || host.endsWith('.workbuddy.ai'),
  defaultOrder: ['paste', 'input', 'drop'],
  findEditor: (doc = document) => lastVisibleMatching(WORKBUDDY_EDITOR_SELECTORS, WORKBUDDY_EXCLUDE, doc),
  findDropTarget: (editor) => workbuddyScope(editor) || editor,
  findUploadScope: (editor, doc = document) => workbuddyScope(editor) || doc.body,
  allowAttachmentSignalsInsideEditor: true,
  attachmentPreviewSelectors: workbuddyCnAdapter.attachmentPreviewSelectors,
  progressSelectors: workbuddyCnAdapter.progressSelectors
}
