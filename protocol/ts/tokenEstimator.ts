function isCjkCodePoint(cp: number): boolean {
  return (
    (cp >= 0x3000 && cp <= 0x303f) ||
    (cp >= 0x3040 && cp <= 0x309f) ||
    (cp >= 0x30a0 && cp <= 0x30ff) ||
    (cp >= 0x3400 && cp <= 0x4dbf) ||
    (cp >= 0x4e00 && cp <= 0x9fff) ||
    (cp >= 0xac00 && cp <= 0xd7af) ||
    (cp >= 0xf900 && cp <= 0xfaff) ||
    (cp >= 0xff00 && cp <= 0xffef) ||
    (cp >= 0x20000 && cp <= 0x2a6df)
  )
}

function isAsciiPunctCodePoint(cp: number): boolean {
  return (
    (cp >= 0x21 && cp <= 0x2f) || (cp >= 0x3a && cp <= 0x40) || (cp >= 0x5b && cp <= 0x60) || (cp >= 0x7b && cp <= 0x7e)
  )
}

/**
 * Deterministic, zero-dependency CJK-aware heuristic LLM token estimator.
 * Must stay bit-for-bit identical to `relay-app/crates/relay-core/src/protocol.rs::estimate_tokens`.
 */
export function estimateTokens(text: string): number {
  if (!text) return 0
  let quarterUnits = 0
  for (const ch of text) {
    const cp = ch.codePointAt(0)
    if (cp === undefined) continue
    if (isCjkCodePoint(cp)) {
      quarterUnits += 4
    } else if (cp <= 0x7f) {
      quarterUnits += isAsciiPunctCodePoint(cp) ? 2 : 1
    } else {
      quarterUnits += 2
    }
  }
  return Math.floor((quarterUnits + 3) / 4)
}

/**
 * Estimate tokens for a file entry; binary or media entries always return 0.
 */
export function estimateEntryTokens(text: string | undefined, isBinary: boolean, isMedia: boolean): number {
  if (isBinary || isMedia || !text) return 0
  return estimateTokens(text)
}

/**
 * Format an estimated token count with a leading `~` prefix, e.g. `~42 tokens`, `~12.4k tokens`, `~1.2M tokens`.
 * Must stay bit-for-bit identical to `relay-app/crates/relay-core/src/protocol.rs::format_tokens`.
 */
export function formatTokens(tokens: number): string {
  if (!Number.isFinite(tokens) || tokens <= 0) return '~0 tokens'
  const n = Math.floor(tokens)
  if (n < 1_000) {
    return `~${n} tokens`
  }
  if (n < 999_950) {
    const tenths = Math.floor((n + 50) / 100)
    const whole = Math.floor(tenths / 10)
    const frac = tenths % 10
    return frac === 0 ? `~${whole}k tokens` : `~${whole}.${frac}k tokens`
  }
  const tenths = Math.floor((n + 50_000) / 100_000)
  const whole = Math.floor(tenths / 10)
  const frac = tenths % 10
  return frac === 0 ? `~${whole}M tokens` : `~${whole}.${frac}M tokens`
}
