import { lastVisibleMatching, type SiteAdapter } from './types'

const DEEPSEEK_EDITOR_SELECTORS = [
  'textarea#chat-input',
  'textarea[data-testid="chat-input"]',
  'textarea[placeholder*="DeepSeek" i]',
  'textarea[placeholder*="发送消息"]',
  'form textarea',
  'main textarea',
  'div[contenteditable="true"][role="textbox"]',
  'textarea'
]

const DEEPSEEK_EXCLUDE =
  'dialog, [role="dialog"], [role="search"], nav, aside, .ds-markdown, .ds-message, [data-testid^="message-"], [class*="message-list" i], [class*="chat-history" i]'

function deepseekScope(editor: HTMLElement | null): HTMLElement | null {
  if (!editor) return null
  return (
    (editor.closest('form') as HTMLElement | null) ||
    (editor.closest('[class*="chat-input" i]') as HTMLElement | null) ||
    (editor.closest('[class*="composer" i]') as HTMLElement | null) ||
    (editor.closest('[class*="input-box" i]') as HTMLElement | null) ||
    (editor.closest('[class*="editor" i]') as HTMLElement | null) ||
    editor.parentElement
  )
}

export const deepseekAdapter: SiteAdapter = {
  id: 'deepseek',
  displayName: 'DeepSeek',
  matchesHost: (host) => host === 'chat.deepseek.com' || host.endsWith('.chat.deepseek.com'),
  defaultOrder: ['input', 'paste', 'drop'],
  findEditor: (doc = document) => lastVisibleMatching(DEEPSEEK_EDITOR_SELECTORS, DEEPSEEK_EXCLUDE, doc),
  findDropTarget: (editor) => deepseekScope(editor) || editor,
  findUploadScope: (editor, doc = document) =>
    deepseekScope(editor) || (doc.querySelector('form') as HTMLElement | null) || doc.body,
  attachmentPreviewSelectors: [
    '[data-testid*="attachment"]',
    '[data-testid*="file"]',
    '[class*="file-item" i]',
    '[class*="file-card" i]',
    '[class*="attachment" i]',
    'button[aria-label*="Remove"]',
    'button[aria-label*="移除"]',
    'button[aria-label*="删除"]'
  ],
  progressSelectors: [
    '[role="progressbar"]',
    'svg.animate-spin',
    '[class*="loading" i]',
    '[class*="progress" i]',
    '[aria-busy="true"]'
  ]
}
