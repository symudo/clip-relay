import { lastVisibleMatching, type SiteAdapter } from './types'

const CLAUDE_EDITOR_SELECTORS = [
  'div.ProseMirror[contenteditable="true"][data-testid="chat-input"]',
  '[data-testid="chat-input"] div.ProseMirror[contenteditable="true"]',
  'fieldset div.ProseMirror[contenteditable="true"]',
  'div.ProseMirror[contenteditable="true"]',
  'div[contenteditable="true"][role="textbox"]',
  'fieldset textarea',
  'form textarea'
]

const CLAUDE_EXCLUDE =
  'dialog, [role="dialog"], [role="search"], nav, aside, [data-testid="user-message"], [data-testid="assistant-message"], [data-testid^="chat-message-"], .font-claude-message, .font-user-message'

function claudeScope(editor: HTMLElement | null): HTMLElement | null {
  if (!editor) return null
  return (
    (editor.closest('fieldset') as HTMLElement | null) ||
    (editor.closest('[data-testid="chat-input-grid-container"]') as HTMLElement | null) ||
    (editor.closest('[data-testid="composer"]') as HTMLElement | null) ||
    (editor.closest('form') as HTMLElement | null) ||
    (editor.closest('[class*="composer" i]') as HTMLElement | null)
  )
}

export const claudeAdapter: SiteAdapter = {
  id: 'claude',
  displayName: 'Claude',
  matchesHost: (host) => host === 'claude.ai' || host.endsWith('.claude.ai'),
  defaultOrder: ['input', 'paste', 'drop'],
  findEditor: (doc = document) => lastVisibleMatching(CLAUDE_EDITOR_SELECTORS, CLAUDE_EXCLUDE, doc),
  findDropTarget: (editor) => claudeScope(editor) || editor,
  findUploadScope: (editor, doc = document) =>
    claudeScope(editor) ||
    (doc.querySelector('fieldset') as HTMLElement | null) ||
    (doc.querySelector('[data-testid="chat-input-grid-container"]') as HTMLElement | null) ||
    doc.body,
  attachmentPreviewSelectors: [
    '[data-testid="file-thumbnail"]',
    '[data-testid="attachment-item"]',
    '[data-testid*="file-preview"]',
    '[data-testid*="attachment"]',
    'button[aria-label*="Remove"]',
    'button[aria-label*="Delete"]',
    'button[aria-label*="移除"]'
  ],
  progressSelectors: [
    '[role="progressbar"]',
    'svg.animate-spin',
    '[data-testid*="upload-progress"]',
    '[aria-busy="true"]'
  ]
}
