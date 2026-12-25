import { chatgptAdapter } from './chatgpt'
import { aiStudioAdapter, geminiAdapter } from './gemini'
import { genericAdapter } from './generic'
import type { SiteAdapter } from './types'
import { workbuddyCnAdapter, workbuddyGlobalAdapter } from './workbuddy'

export const REGISTERED_ADAPTERS: SiteAdapter[] = [
  geminiAdapter,
  aiStudioAdapter,
  chatgptAdapter,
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
