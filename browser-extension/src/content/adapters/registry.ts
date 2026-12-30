import { chatgptAdapter } from './chatgpt'
import { claudeAdapter } from './claude'
import { deepseekAdapter } from './deepseek'
import { aiStudioAdapter, geminiAdapter } from './gemini'
import { genericAdapter } from './generic'
import { perplexityAdapter } from './perplexity'
import type { SiteAdapter } from './types'
import { workbuddyCnAdapter, workbuddyGlobalAdapter } from './workbuddy'

export const REGISTERED_ADAPTERS: SiteAdapter[] = [
  geminiAdapter,
  aiStudioAdapter,
  chatgptAdapter,
  claudeAdapter,
  deepseekAdapter,
  perplexityAdapter,
  workbuddyCnAdapter,
  workbuddyGlobalAdapter
]

export function resolveSiteAdapter(hostname: string): SiteAdapter {
  const lower = (hostname || '').trim().toLowerCase()
  for (const adapter of REGISTERED_ADAPTERS) {
    if (adapter.matchesHost(lower)) return adapter
  }
  return genericAdapter
}
