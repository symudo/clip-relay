#!/usr/bin/env node
/**
 * Zero-dependency WCAG 2.2 AA contrast verification script for ClipRelay.
 * Verifies sidepanel light/dark CSS tokens and content overlay styles against
 * SC 1.4.3 (>= 4.5:1 normal text) and SC 1.4.11 (>= 3.0:1 UI components).
 */
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const ROOT = path.resolve(__dirname, '..')
const SIDEPANEL_CSS_PATH = path.join(ROOT, 'browser-extension/src/sidepanel/styles.css')
const OVERLAY_TS_PATH = path.join(ROOT, 'browser-extension/src/content/overlay.ts')

function parseColor(str) {
  const clean = str.trim()
  if (clean.startsWith('#')) {
    const hex = clean.slice(1)
    if (hex.length === 3) {
      return [
        Number.parseInt(hex[0] + hex[0], 16),
        Number.parseInt(hex[1] + hex[1], 16),
        Number.parseInt(hex[2] + hex[2], 16),
        1
      ]
    }
    if (hex.length === 6) {
      return [
        Number.parseInt(hex.slice(0, 2), 16),
        Number.parseInt(hex.slice(2, 4), 16),
        Number.parseInt(hex.slice(4, 6), 16),
        1
      ]
    }
  }
  const match = clean.match(/^rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)(?:\s*,\s*([\d.]+))?\s*\)$/)
  if (match) {
    return [
      Number.parseInt(match[1], 10),
      Number.parseInt(match[2], 10),
      Number.parseInt(match[3], 10),
      match[4] !== undefined ? Number.parseFloat(match[4]) : 1
    ]
  }
  throw new Error(`Unsupported color value: ${str}`)
}

function compositeOver(fg, bg) {
  const alpha = fg[3]
  return [
    Math.round(fg[0] * alpha + bg[0] * (1 - alpha)),
    Math.round(fg[1] * alpha + bg[1] * (1 - alpha)),
    Math.round(fg[2] * alpha + bg[2] * (1 - alpha)),
    1
  ]
}

function relativeLuminance([r, g, b]) {
  const linearize = (channel) => {
    const c = channel / 255
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4
  }
  return 0.2126 * linearize(r) + 0.7152 * linearize(g) + 0.0722 * linearize(b)
}

function contrastRatio(fgStr, bgStr, baseBgStr) {
  let bg = parseColor(bgStr)
  if (bg[3] < 1) {
    if (!baseBgStr) throw new Error(`Base background required to composite ${bgStr}`)
    bg = compositeOver(bg, parseColor(baseBgStr))
  }
  let fg = parseColor(fgStr)
  if (fg[3] < 1) {
    fg = compositeOver(fg, bg)
  }
  const l1 = relativeLuminance(fg)
  const l2 = relativeLuminance(bg)
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05)
}

function extractVars(cssBlock) {
  const vars = {}
  const re = /(--[a-z0-9-]+)\s*:\s*([^;]+);/gi
  for (const match of cssBlock.matchAll(re)) {
    vars[match[1]] = match[2].trim()
  }
  return vars
}

function resolveToken(vars, tokenName, depth = 0) {
  if (depth > 8) throw new Error(`Circular CSS variable reference: ${tokenName}`)
  const value = vars[tokenName]
  if (!value) throw new Error(`Missing CSS token: ${tokenName}`)
  const varRef = value.match(/^var\((--[a-z0-9-]+)\)$/i)
  if (varRef) return resolveToken(vars, varRef[1], depth + 1)
  return value
}

function extractBlockAfter(css, marker) {
  const idx = css.indexOf(marker)
  if (idx < 0) throw new Error(`Could not find selector block: ${marker}`)
  const openBrace = css.indexOf('{', idx)
  let depth = 0
  for (let i = openBrace; i < css.length; i++) {
    if (css[i] === '{') depth++
    else if (css[i] === '}') {
      depth--
      if (depth === 0) return css.slice(openBrace + 1, i)
    }
  }
  throw new Error(`Unclosed CSS block for: ${marker}`)
}

function runSidepanelChecks(themeName, tokens) {
  const val = (name) => resolveToken(tokens, name)
  const pairs = [
    // Normal text (SC 1.4.3 >= 4.5:1)
    { label: '--text on --bg', fg: val('--text'), bg: val('--bg'), min: 4.5 },
    { label: '--text on --surface', fg: val('--text'), bg: val('--surface'), min: 4.5 },
    { label: '--text on --seg-active', fg: val('--text'), bg: val('--seg-active'), min: 4.5 },
    { label: '--nav-text on --bg', fg: val('--nav-text'), bg: val('--bg'), min: 4.5 },
    { label: '--muted on --bg', fg: val('--muted'), bg: val('--bg'), min: 4.5 },
    { label: '--muted on --surface', fg: val('--muted'), bg: val('--surface'), min: 4.5 },
    { label: '--muted on --seg-bg', fg: val('--muted'), bg: val('--seg-bg'), min: 4.5 },
    { label: '--muted on --fill', fg: val('--muted'), bg: val('--fill'), min: 4.5 },
    { label: '--fill-fg on --fill', fg: val('--fill-fg'), bg: val('--fill'), min: 4.5 },
    { label: '--accent-on-fill on --accent-fill', fg: val('--accent-on-fill'), bg: val('--accent-fill'), min: 4.5 },
    {
      label: '--accent-on-fill on --accent-fill-hover',
      fg: val('--accent-on-fill'),
      bg: val('--accent-fill-hover'),
      min: 4.5
    },
    { label: '--accent-fg on --bg', fg: val('--accent-fg'), bg: val('--bg'), min: 4.5 },
    { label: '--accent-fg on --surface', fg: val('--accent-fg'), bg: val('--surface'), min: 4.5 },
    {
      label: '--accent-fg on --accent-soft (over --bg)',
      fg: val('--accent-fg'),
      bg: val('--accent-soft'),
      base: val('--bg'),
      min: 4.5
    },
    {
      label: '--accent-fg on --accent-soft (over --surface)',
      fg: val('--accent-fg'),
      bg: val('--accent-soft'),
      base: val('--surface'),
      min: 4.5
    },
    { label: '--success-fg on --bg', fg: val('--success-fg'), bg: val('--bg'), min: 4.5 },
    { label: '--danger-on-fill on --danger-fill', fg: val('--danger-on-fill'), bg: val('--danger-fill'), min: 4.5 },
    {
      label: '--danger-fg on --danger-bg (over --bg)',
      fg: val('--danger-fg'),
      bg: val('--danger-bg'),
      base: val('--bg'),
      min: 4.5
    },
    {
      label: '--danger-fg on --danger-bg (over --surface)',
      fg: val('--danger-fg'),
      bg: val('--danger-bg'),
      base: val('--surface'),
      min: 4.5
    },
    {
      label: '--tint-blue-fg on --tint-blue-bg',
      fg: val('--tint-blue-fg'),
      bg: val('--tint-blue-bg'),
      base: val('--surface'),
      min: 4.5
    },
    {
      label: '--tint-indigo-fg on --tint-indigo-bg',
      fg: val('--tint-indigo-fg'),
      bg: val('--tint-indigo-bg'),
      base: val('--surface'),
      min: 4.5
    },
    {
      label: '--tint-teal-fg on --tint-teal-bg',
      fg: val('--tint-teal-fg'),
      bg: val('--tint-teal-bg'),
      base: val('--surface'),
      min: 4.5
    },
    {
      label: '--tint-amber-fg on --tint-amber-bg',
      fg: val('--tint-amber-fg'),
      bg: val('--tint-amber-bg'),
      base: val('--surface'),
      min: 4.5
    },
    {
      label: '--tint-gray-fg on --tint-gray-bg',
      fg: val('--tint-gray-fg'),
      bg: val('--tint-gray-bg'),
      base: val('--surface'),
      min: 4.5
    },
    {
      label: '--tint-green-fg on --tint-green-bg',
      fg: val('--tint-green-fg'),
      bg: val('--tint-green-bg'),
      base: val('--surface'),
      min: 4.5
    },
    {
      label: '--tint-red-fg on --tint-red-bg',
      fg: val('--tint-red-fg'),
      bg: val('--tint-red-bg'),
      base: val('--surface'),
      min: 4.5
    },
    // Non-text UI component boundaries (SC 1.4.11 >= 3.0:1)
    { label: '--switch-off on --surface (UI)', fg: val('--switch-off'), bg: val('--surface'), min: 3.0 },
    { label: '--border-strong on --surface (UI)', fg: val('--border-strong'), bg: val('--surface'), min: 3.0 },
    { label: '--border-strong on --bg (UI)', fg: val('--border-strong'), bg: val('--bg'), min: 3.0 }
  ]

  let failures = 0
  for (const pair of pairs) {
    const ratio = contrastRatio(pair.fg, pair.bg, pair.base)
    const pass = ratio >= pair.min
    if (!pass) {
      failures++
      console.error(`FAIL [${themeName}] ${pair.label}: ${ratio.toFixed(2)}:1 (min ${pair.min.toFixed(1)}:1)`)
    }
  }
  return { total: pairs.length, failures }
}

function runOverlayChecks(overlaySrc) {
  const cssMatch = overlaySrc.match(/export const OVERLAY_CSS = `([\s\S]*?)`/)
  if (!cssMatch) throw new Error('Could not locate OVERLAY_CSS in overlay.ts')
  const css = cssMatch[1]

  const toastBg = css.match(/\.bc-toast\s*\{[^}]*background:\s*([^;]+);/)?.[1]?.trim()
  const toastFg = css.match(/\.bc-toast\s*\{[^}]*color:\s*([^;]+);/)?.[1]?.trim()
  const primaryBg = css.match(/\.bc-btn\[data-primary="1"\]\s*\{[^}]*background:\s*([^;]+);/)?.[1]?.trim()
  const primaryFg = css.match(/\.bc-btn\[data-primary="1"\]\s*\{[^}]*color:\s*([^;]+);/)?.[1]?.trim()
  const primaryHoverBg = css.match(/\.bc-btn\[data-primary="1"\]:hover\s*\{[^}]*background:\s*([^;]+);/)?.[1]?.trim()
  const closeFg = css.match(/\.bc-close\s*\{[^}]*color:\s*([^;]+);/)?.[1]?.trim()
  const btnBorder = css.match(/\.bc-btn\s*\{[^}]*border:\s*1px solid\s*([^;]+);/)?.[1]?.trim()

  const pairs = [
    { label: '.bc-toast text on background', fg: toastFg, bg: toastBg, base: '#ffffff', min: 4.5 },
    { label: '.bc-btn[data-primary="1"] text', fg: primaryFg, bg: primaryBg, min: 4.5 },
    { label: '.bc-btn[data-primary="1"]:hover text', fg: primaryFg, bg: primaryHoverBg, min: 4.5 },
    { label: '.bc-close glyph on toast background', fg: closeFg, bg: toastBg, base: '#ffffff', min: 4.5 },
    { label: '.bc-btn border on toast background (UI)', fg: btnBorder, bg: toastBg, base: '#ffffff', min: 3.0 }
  ]

  let failures = 0
  for (const pair of pairs) {
    const ratio = contrastRatio(pair.fg, pair.bg, pair.base)
    if (ratio < pair.min) {
      failures++
      console.error(`FAIL [overlay] ${pair.label}: ${ratio.toFixed(2)}:1 (min ${pair.min.toFixed(1)}:1)`)
    }
  }
  return { total: pairs.length, failures }
}

const css = fs.readFileSync(SIDEPANEL_CSS_PATH, 'utf8')
const overlaySrc = fs.readFileSync(OVERLAY_TS_PATH, 'utf8')

const lightVars = extractVars(extractBlockAfter(css, ':root'))
const darkVars = { ...lightVars, ...extractVars(extractBlockAfter(css, 'html[data-theme="dark"]')) }
const mediaDarkBlock = extractBlockAfter(css, '@media (prefers-color-scheme: dark)')
const mediaDarkVars = {
  ...lightVars,
  ...extractVars(extractBlockAfter(mediaDarkBlock, 'html:not([data-theme="light"])'))
}

const results = [
  runSidepanelChecks('sidepanel:light', lightVars),
  runSidepanelChecks('sidepanel:dark', darkVars),
  runSidepanelChecks('sidepanel:prefers-dark', mediaDarkVars),
  runOverlayChecks(overlaySrc)
]

const totalChecks = results.reduce((sum, r) => sum + r.total, 0)
const totalFailures = results.reduce((sum, r) => sum + r.failures, 0)

if (totalFailures > 0) {
  console.error(`Contrast verification failed: ${totalFailures} / ${totalChecks} checks failed.`)
  process.exit(1)
}

console.log(`Contrast verification passed: ${totalChecks} / ${totalChecks} WCAG 2.2 AA pairs OK.`)
