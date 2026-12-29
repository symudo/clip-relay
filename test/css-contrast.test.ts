import * as assert from 'node:assert/strict'
import * as fs from 'node:fs'
import * as path from 'node:path'
import { describe, it } from 'node:test'

type RGB = [number, number, number]
type RGBA = [number, number, number, number]

const REPO_ROOT = path.resolve(__dirname, '..', '..')
const SIDEPANEL_CSS = path.join(REPO_ROOT, 'browser-extension', 'src', 'sidepanel', 'styles.css')
const TAURI_CSS = path.join(REPO_ROOT, 'relay-app', 'crates', 'relay-tauri', 'frontend', 'styles.css')

function extractBlockVars(css: string, selectorRegex: RegExp): Record<string, string> {
  const match = css.match(selectorRegex)
  assert.ok(match?.[1], `Expected CSS block matching ${selectorRegex}`)
  const vars: Record<string, string> = {}
  const propRe = /(--[a-z0-9-]+)\s*:\s*([^;]+);/gi
  for (const m of match[1].matchAll(propRe)) {
    vars[m[1]] = m[2].trim()
  }
  return vars
}

function hslToRgb(h: number, sPct: number, lPct: number): RGB {
  const s = sPct / 100
  const l = lPct / 100
  const c = (1 - Math.abs(2 * l - 1)) * s
  const x = c * (1 - Math.abs(((h / 60) % 2) - 1))
  const m = l - c / 2
  let r1 = 0
  let g1 = 0
  let b1 = 0
  if (h < 60) [r1, g1, b1] = [c, x, 0]
  else if (h < 120) [r1, g1, b1] = [x, c, 0]
  else if (h < 180) [r1, g1, b1] = [0, c, x]
  else if (h < 240) [r1, g1, b1] = [0, x, c]
  else if (h < 300) [r1, g1, b1] = [x, 0, c]
  else [r1, g1, b1] = [c, 0, x]
  return [Math.round((r1 + m) * 255), Math.round((g1 + m) * 255), Math.round((b1 + m) * 255)]
}

function parseColor(raw: string): RGBA {
  const value = raw.trim()
  const hexMatch = value.match(/^#([0-9a-f]{6})$/i)
  if (hexMatch) {
    const h = hexMatch[1]
    return [parseInt(h.slice(0, 2), 16), parseInt(h.slice(2, 4), 16), parseInt(h.slice(4, 6), 16), 1]
  }
  const rgbaMatch = value.match(/^rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)(?:\s*,\s*([\d.]+))?\s*\)$/i)
  if (rgbaMatch) {
    return [
      Number(rgbaMatch[1]),
      Number(rgbaMatch[2]),
      Number(rgbaMatch[3]),
      rgbaMatch[4] !== undefined ? Number(rgbaMatch[4]) : 1
    ]
  }
  const hslTripletMatch = value.match(/^([\d.]+)\s+([\d.]+)%\s+([\d.]+)%$/)
  if (hslTripletMatch) {
    const [r, g, b] = hslToRgb(Number(hslTripletMatch[1]), Number(hslTripletMatch[2]), Number(hslTripletMatch[3]))
    return [r, g, b, 1]
  }
  throw new Error(`Unsupported color format: "${raw}"`)
}

function compositeOver(fg: RGBA, bg: RGB): RGB {
  const a = fg[3]
  return [
    Math.round(fg[0] * a + bg[0] * (1 - a)),
    Math.round(fg[1] * a + bg[1] * (1 - a)),
    Math.round(fg[2] * a + bg[2] * (1 - a))
  ]
}

function relativeLuminance([r, g, b]: RGB): number {
  const [R, G, B] = [r, g, b].map((channel) => {
    const s = channel / 255
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4
  })
  return 0.2126 * R + 0.7152 * G + 0.0722 * B
}

function contrastRatio(c1: RGB, c2: RGB): number {
  const l1 = relativeLuminance(c1)
  const l2 = relativeLuminance(c2)
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05)
}

function solid(raw: string): RGB {
  const [r, g, b, a] = parseColor(raw)
  assert.equal(a, 1, `Expected opaque color for "${raw}"`)
  return [r, g, b]
}

function assertMinContrast(label: string, fg: RGB, bg: RGB, minRatio = 4.5): void {
  const ratio = contrastRatio(fg, bg)
  assert.ok(
    ratio >= minRatio,
    `${label}: contrast ${ratio.toFixed(2)}:1 is below required ${minRatio}:1 (fg=rgb(${fg.join(',')}), bg=rgb(${bg.join(',')}))`
  )
}

describe('WCAG 2.2 SC 1.4.3 CSS Color Token Contrast', () => {
  it('browser-extension sidepanel light tokens meet >= 4.5:1 minimum contrast', () => {
    const css = fs.readFileSync(SIDEPANEL_CSS, 'utf8')
    const light = extractBlockVars(css, /:root\s*\{([\s\S]*?)\n\}/)

    const bg = solid(light['--bg'])
    const surface = solid(light['--surface'])
    const fill = solid(light['--fill'])
    const segBg = solid(light['--seg-bg'])

    const muted = solid(light['--muted'])
    const fillFg = solid(light['--fill-fg'])
    const accent = solid(light['--accent'])
    const accentBg = solid(light['--accent-bg'])
    const accentBgHover = solid(light['--accent-bg-hover'])
    const accentContrast = solid(light['--accent-contrast'])
    const successFg = solid(light['--success-fg'])
    const danger = solid(light['--danger'])
    const dangerSolid = solid(light['--danger-solid'])

    const accentSoftOnBg = compositeOver(parseColor(light['--accent-soft']), bg)
    const accentSoftOnSurface = compositeOver(parseColor(light['--accent-soft']), surface)
    const dangerBgOnSurface = compositeOver(parseColor(light['--danger-bg']), surface)

    assertMinContrast('sidepanel light --muted on --bg', muted, bg, 6.3)
    assertMinContrast('sidepanel light --muted on --surface', muted, surface, 4.5)
    assertMinContrast('sidepanel light --muted on --fill', muted, fill, 4.5)
    assertMinContrast('sidepanel light --muted on --seg-bg', muted, segBg, 4.5)
    assertMinContrast('sidepanel light --fill-fg on --fill', fillFg, fill, 4.5)

    assertMinContrast('sidepanel light --accent on --surface', accent, surface, 5.8)
    assertMinContrast('sidepanel light --accent on --bg', accent, bg, 4.5)
    assertMinContrast('sidepanel light --accent on --accent-soft/--bg (active nav)', accent, accentSoftOnBg, 4.5)
    assertMinContrast(
      'sidepanel light --accent on --accent-soft/--surface (pill/hint)',
      accent,
      accentSoftOnSurface,
      4.5
    )
    assertMinContrast('sidepanel light --accent-contrast on --accent-bg (.btn-primary)', accentContrast, accentBg, 4.5)
    assertMinContrast(
      'sidepanel light --accent-contrast on --accent-bg-hover (.btn-primary:hover)',
      accentContrast,
      accentBgHover,
      4.5
    )

    assertMinContrast('sidepanel light --success-fg on --bg', successFg, bg, 4.9)
    assertMinContrast('sidepanel light --danger on --surface', danger, surface, 4.5)
    assertMinContrast('sidepanel light --danger on --danger-bg/--surface', danger, dangerBgOnSurface, 4.5)
    assertMinContrast('sidepanel light white on --danger-solid (.btn-danger)', [255, 255, 255], dangerSolid, 4.5)
    assertMinContrast(
      'sidepanel light .sensitive-tag',
      solid(light['--tint-red-fg']),
      solid(light['--tint-red-bg']),
      4.5
    )
  })

  it('browser-extension sidepanel dark tokens meet >= 4.5:1 contrast and match prefers-color-scheme: dark', () => {
    const css = fs.readFileSync(SIDEPANEL_CSS, 'utf8')
    const dark = extractBlockVars(css, /html\[data-theme="dark"\]\s*\{([\s\S]*?)\n\}/)
    const mediaDark = extractBlockVars(
      css,
      /@media\s*\(prefers-color-scheme:\s*dark\)\s*\{\s*html:not\(\[data-theme="light"\]\)\s*\{([\s\S]*?)\n\s*\}\s*\n\}/
    )

    for (const key of [
      '--muted',
      '--accent',
      '--accent-bg',
      '--danger',
      '--danger-solid',
      '--tint-red-bg',
      '--tint-red-fg'
    ]) {
      assert.equal(
        mediaDark[key],
        dark[key],
        `prefers-color-scheme: dark token ${key} should match html[data-theme="dark"]`
      )
    }

    const bg = solid(dark['--bg'])
    const surface = solid(dark['--surface'])
    const fill = solid(dark['--fill'])
    const segBg = solid(dark['--seg-bg'])

    const muted = solid(dark['--muted'])
    const fillFg = solid(dark['--fill-fg'])
    const accent = solid(dark['--accent'])
    const accentBg = solid(dark['--accent-bg'])
    const accentBgHover = solid(dark['--accent-bg-hover'])
    const accentContrast = solid(dark['--accent-contrast'])
    const successFg = solid(dark['--success-fg'])
    const danger = solid(dark['--danger'])
    const dangerSolid = solid(dark['--danger-solid'])

    const accentSoftOnBg = compositeOver(parseColor(dark['--accent-soft']), bg)
    const accentSoftOnSurface = compositeOver(parseColor(dark['--accent-soft']), surface)
    const dangerBgOnSurface = compositeOver(parseColor(dark['--danger-bg']), surface)
    const sensitiveTagBg = compositeOver(parseColor(dark['--tint-red-bg']), dangerBgOnSurface)

    assertMinContrast('sidepanel dark --muted on --fill', muted, fill, 4.5)
    assertMinContrast('sidepanel dark --muted on --seg-bg', muted, segBg, 4.5)
    assertMinContrast('sidepanel dark --muted on --surface', muted, surface, 4.5)
    assertMinContrast('sidepanel dark --fill-fg on --fill', fillFg, fill, 4.5)

    assertMinContrast('sidepanel dark --accent on --accent-soft/--bg (active nav)', accent, accentSoftOnBg, 6.2)
    assertMinContrast(
      'sidepanel dark --accent on --accent-soft/--surface (pill/hint)',
      accent,
      accentSoftOnSurface,
      4.5
    )
    assertMinContrast('sidepanel dark --accent-contrast on --accent-bg (.btn-primary)', accentContrast, accentBg, 4.5)
    assertMinContrast(
      'sidepanel dark --accent-contrast on --accent-bg-hover (.btn-primary:hover)',
      accentContrast,
      accentBgHover,
      4.5
    )

    assertMinContrast('sidepanel dark --success-fg on --bg', successFg, bg, 4.5)
    assertMinContrast('sidepanel dark --danger on --surface', danger, surface, 4.5)
    assertMinContrast('sidepanel dark --danger on --danger-bg/--surface', danger, dangerBgOnSurface, 4.5)
    assertMinContrast('sidepanel dark white on --danger-solid (.btn-danger)', [255, 255, 255], dangerSolid, 4.5)
    assertMinContrast(
      'sidepanel dark .sensitive-tag on .file-row.sensitive',
      solid(dark['--tint-red-fg']),
      sensitiveTagBg,
      4.5
    )
  })

  it('Tauri desktop light and dark tokens meet >= 4.5:1 minimum contrast', () => {
    const css = fs.readFileSync(TAURI_CSS, 'utf8')
    const light = extractBlockVars(css, /:root\s*\{([\s\S]*?)\n\}/)
    const dark = extractBlockVars(css, /html\[data-theme="dark"\]\s*\{([\s\S]*?)\n\}/)

    // Light theme
    const lightBg = solid(light['--background'])
    const lightMuted = solid(light['--muted'])
    const lightMutedFg = solid(light['--muted-foreground'])
    const lightPrimary = solid(light['--primary'])
    const lightKbdFg = solid(light['--kbd-fg'])
    const lightKbdPrimaryFg = solid(light['--kbd-primary-fg'])

    assertMinContrast('Tauri light --muted-foreground on --background', lightMutedFg, lightBg, 6.6)
    assertMinContrast('Tauri light --muted-foreground on --muted (inactive .seg-tab)', lightMutedFg, lightMuted, 4.5)
    assertMinContrast('Tauri light #btn-paste > kbd on --background', lightKbdFg, lightBg, 6.6)
    assertMinContrast('Tauri light #btn-export-ai > kbd on --primary', lightKbdPrimaryFg, lightPrimary, 4.5)

    // Dark theme
    const darkBg = solid(dark['--background'])
    const darkMuted = solid(dark['--muted'])
    const darkMutedFg = solid(dark['--muted-foreground'])
    const darkPrimary = solid(dark['--primary'])
    const darkKbdFg = solid(dark['--kbd-fg'])
    const darkKbdPrimaryFg = solid(dark['--kbd-primary-fg'])
    const darkTokCom = solid(dark['--tok-com'])

    assertMinContrast('Tauri dark --muted-foreground on --background', darkMutedFg, darkBg, 4.5)
    assertMinContrast('Tauri dark --muted-foreground on --muted (inactive .seg-tab)', darkMutedFg, darkMuted, 4.5)
    assertMinContrast('Tauri dark #btn-paste > kbd on --background', darkKbdFg, darkBg, 4.5)
    assertMinContrast('Tauri dark #btn-export-ai > kbd on --primary', darkKbdPrimaryFg, darkPrimary, 4.5)
    assertMinContrast('Tauri dark --tok-com on --background', darkTokCom, darkBg, 4.5)
  })
})
