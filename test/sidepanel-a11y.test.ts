import * as assert from 'node:assert/strict'
import * as fs from 'node:fs'
import * as path from 'node:path'
import { describe, it } from 'node:test'

const SWITCH_IDS = [
  'set-auto-long',
  'set-auto-bc',
  'set-smart-name',
  'set-exclude-sensitive',
  'set-skip-binary'
] as const

function extractFunctionBody(source: string, signaturePrefix: string): string {
  const startIdx = source.indexOf(signaturePrefix)
  assert.ok(startIdx >= 0, `Expected to find "${signaturePrefix}" in sidepanel/main.ts`)
  const openBrace = source.indexOf('{', startIdx)
  assert.ok(openBrace >= 0, `Expected opening brace for "${signaturePrefix}"`)

  let depth = 0
  for (let i = openBrace; i < source.length; i++) {
    const ch = source[i]
    if (ch === '{') depth++
    else if (ch === '}') {
      depth--
      if (depth === 0) {
        return source.slice(openBrace + 1, i)
      }
    }
  }
  assert.fail(`Unbalanced braces while extracting "${signaturePrefix}"`)
}

function parseCssRuleBlocks(css: string): Array<{ selectors: string[]; body: string }> {
  const stripped = css.replace(/\/\*[\s\S]*?\*\//g, '')
  const blocks: Array<{ selectors: string[]; body: string }> = []
  const rulePattern = /([^{}@]+)\{([^{}]+)\}/g
  for (const match of stripped.matchAll(rulePattern)) {
    const rawSelectors = match[1].trim()
    const body = match[2].trim()
    if (!rawSelectors || !body) continue
    const selectors = rawSelectors
      .split(',')
      .map((s) => s.replace(/\s+/g, ' ').trim())
      .filter(Boolean)
    blocks.push({ selectors, body })
  }
  return blocks
}

describe('Sidepanel WCAG 2.2 accessibility regressions', () => {
  const htmlPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/index.html')
  const settingsTsPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/settingsController.ts')
  const workbenchViewTsPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/workbenchView.ts')
  const cssPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/styles.css')

  const html = fs.readFileSync(htmlPath, 'utf8')
  const settingsTs = fs.readFileSync(settingsTsPath, 'utf8')
  const workbenchViewTs = fs.readFileSync(workbenchViewTsPath, 'utf8')
  const css = fs.readFileSync(cssPath, 'utf8')

  it('declares role="switch" and aria-checked on all five switch inputs in index.html', () => {
    for (const id of SWITCH_IDS) {
      const tagMatch = html.match(new RegExp(`<input\\b[^>]*\\bid="${id}"[^>]*>`))
      assert.ok(tagMatch, `Expected <input id="${id}"> in sidepanel/index.html`)
      const tag = tagMatch[0]
      assert.match(tag, /\btype="checkbox"/, `${id} should be a checkbox input`)
      assert.match(tag, /\brole="switch"/, `${id} should declare role="switch"`)
      assert.match(tag, /\baria-checked="(?:true|false)"/, `${id} should declare aria-checked`)
    }
  })

  it('syncs aria-checked in setSwitchChecked and applies it to all five switches in applySettingsToControls', () => {
    const helperBody = extractFunctionBody(settingsTs, 'function setSwitchChecked(')
    assert.match(helperBody, /\.checked\s*=\s*checked/, 'setSwitchChecked should update .checked')
    assert.match(
      helperBody,
      /\.setAttribute\(\s*['"]aria-checked['"]\s*,\s*checked\s*\?\s*['"]true['"]\s*:\s*['"]false['"]\s*\)/,
      'setSwitchChecked should sync aria-checked'
    )

    const applyBody = extractFunctionBody(settingsTs, 'function applySettingsToControls(')
    for (const id of SWITCH_IDS) {
      assert.match(
        applyBody,
        new RegExp(`setSwitchChecked\\(\\s*['"]${id}['"]\\s*,`),
        `applySettingsToControls should sync ${id} via setSwitchChecked`
      )
    }
  })

  it('updates aria-checked inside each switch change listener in settingsController.ts', () => {
    for (const id of SWITCH_IDS) {
      const marker = `$('${id}').addEventListener('change',`
      const startIdx = settingsTs.indexOf(marker)
      assert.ok(startIdx >= 0, `Expected change listener for ${id} in sidepanel/settingsController.ts`)
      const listenerBody = extractFunctionBody(settingsTs.slice(startIdx), marker)
      assert.match(
        listenerBody,
        /\.setAttribute\(\s*['"]aria-checked['"]\s*,\s*[^)]*\.checked\s*\?\s*['"]true['"]\s*:\s*['"]false['"]\s*\)/,
        `change listener for ${id} should update aria-checked`
      )
    }
  })

  it('renders sibling label.file-row-main and button.row-remove-btn inside div.file-row without nesting button in label', () => {
    const renderBody = extractFunctionBody(workbenchViewTs, 'function renderFileList(')

    assert.match(renderBody, /const\s+row\s*=\s*document\.createElement\(\s*['"]div['"]\s*\)/)
    assert.match(renderBody, /row\.className\s*=\s*`file-row/)
    assert.match(renderBody, /const\s+mainLabel\s*=\s*document\.createElement\(\s*['"]label['"]\s*\)/)
    assert.match(renderBody, /mainLabel\.className\s*=\s*['"]file-row-main['"]/)
    assert.match(renderBody, /const\s+rmBtn\s*=\s*document\.createElement\(\s*['"]button['"]\s*\)/)
    assert.match(renderBody, /rmBtn\.className\s*=\s*['"]row-remove-btn['"]/)
    assert.match(renderBody, /rmBtn\.setAttribute\(\s*['"]aria-label['"]\s*,/)

    // Sibling attachment to div.file-row
    assert.match(renderBody, /row\.append\(\s*mainLabel\s*,\s*rmBtn\s*\)/)

    // Ensure rmBtn is never appended inside mainLabel
    assert.doesNotMatch(renderBody, /mainLabel\.append(?:Child)?\([^)]*\brmBtn\b/)
  })

  it('defines :focus-visible outline styles for inputs, buttons, .mac-switch, and .file-checkbox in styles.css', () => {
    const rules = parseCssRuleBlocks(css)
    const hasFocusOutline = (predicate: (selector: string) => boolean): boolean =>
      rules.some((rule) => /\boutline\s*:\s*[^;]+/.test(rule.body) && rule.selectors.some(predicate))

    assert.ok(
      hasFocusOutline((s) => s === '.input:focus-visible'),
      'styles.css should define an outline on .input:focus-visible'
    )
    assert.ok(
      hasFocusOutline((s) => s === '.select:focus-visible'),
      'styles.css should define an outline on .select:focus-visible'
    )
    assert.ok(
      hasFocusOutline((s) => s === '.textarea:focus-visible'),
      'styles.css should define an outline on .textarea:focus-visible'
    )
    assert.ok(
      hasFocusOutline((s) => s === 'button:focus-visible'),
      'styles.css should define an outline on button:focus-visible'
    )
    assert.ok(
      hasFocusOutline((s) => s.includes('.mac-switch') && s.includes(':focus-visible')),
      'styles.css should define an outline on .mac-switch :focus-visible'
    )
    assert.ok(
      hasFocusOutline((s) => s === '.file-checkbox:focus-visible'),
      'styles.css should define an outline on .file-checkbox:focus-visible'
    )
  })

  function extractDivBlockById(markup: string, id: string): string {
    const startRegex = new RegExp(`<div\\b[^>]*\\bid="${id}"[^>]*>`)
    const match = startRegex.exec(markup)
    assert.ok(match, `Expected <div id="${id}"> in sidepanel/index.html`)
    const startIdx = match.index
    const tagRegex = /<\/?div\b[^>]*>/g
    tagRegex.lastIndex = startIdx
    let depth = 0
    for (let tag = tagRegex.exec(markup); tag !== null; tag = tagRegex.exec(markup)) {
      if (tag[0].startsWith('</div')) {
        depth--
        if (depth === 0) {
          return markup.slice(startIdx, tagRegex.lastIndex)
        }
      } else {
        depth++
      }
    }
    assert.fail(`Unbalanced <div> tags while extracting #${id}`)
  }

  it('uses wrapping .notice-banner-* classes instead of .truncate on both secret banners in index.html', () => {
    const banners = [
      {
        id: 'plain-text-secret-banner',
        textId: 'plain-text-secret-text',
        buttonIds: ['btn-redact-plain-text', 'btn-undo-redact-plain-text']
      },
      {
        id: 'sensitive-banner',
        textId: 'sensitive-text',
        buttonIds: ['btn-redact-sensitive', 'btn-undo-redact-sensitive', 'btn-exclude-sensitive']
      }
    ] as const

    for (const banner of banners) {
      const block = extractDivBlockById(html, banner.id)
      assert.match(block, /\brole="alert"/, `#${banner.id} should preserve role="alert"`)
      assert.match(block, /\bclass="[^"]*\bhidden\b[^"]*"/, `#${banner.id} should preserve .hidden`)
      assert.doesNotMatch(block, /\bclass="[^"]*\btruncate\b[^"]*"/, `#${banner.id} must not use .truncate`)
      assert.match(block, /\bclass="[^"]*\bnotice-banner-row\b[^"]*"/, `#${banner.id} should use .notice-banner-row`)
      assert.match(block, /\bclass="[^"]*\bnotice-banner-lead\b[^"]*"/, `#${banner.id} should use .notice-banner-lead`)
      assert.match(
        block,
        new RegExp(`<span\\b[^>]*\\bid="${banner.textId}"[^>]*\\bclass="[^"]*\\bnotice-banner-text\\b[^"]*"[^>]*>`),
        `#${banner.textId} should use .notice-banner-text`
      )
      assert.match(
        block,
        /\bclass="[^"]*\bnotice-banner-actions\b[^"]*"/,
        `#${banner.id} should use .notice-banner-actions`
      )
      for (const btnId of banner.buttonIds) {
        assert.match(block, new RegExp(`\\bid="${btnId}"`), `#${banner.id} should preserve #${btnId}`)
      }
    }
  })

  it('defines wrapping .notice-banner-* reflow styles in styles.css while keeping .truncate intact', () => {
    const rules = parseCssRuleBlocks(css)
    const findRule = (selector: string): string => {
      const found = rules.find((r) => r.selectors.includes(selector))
      assert.ok(found, `Expected CSS rule for "${selector}" in styles.css`)
      return found.body
    }

    const rowBody = findRule('.notice-banner-row')
    assert.match(rowBody, /\bdisplay\s*:\s*flex\b/)
    assert.match(rowBody, /\balign-items\s*:\s*flex-start\b/)
    assert.match(rowBody, /\bjustify-content\s*:\s*space-between\b/)
    assert.match(rowBody, /\bflex-wrap\s*:\s*wrap\b/)

    const leadBody = findRule('.notice-banner-lead')
    assert.match(leadBody, /\bdisplay\s*:\s*flex\b/)
    assert.match(leadBody, /\balign-items\s*:\s*flex-start\b/)
    assert.match(leadBody, /\bmin-width\s*:\s*0\b/)

    const leadIconBody = findRule('.notice-banner-lead > .ic')
    assert.match(leadIconBody, /\bmargin-top\s*:\s*2px\b/)

    const textBody = findRule('.notice-banner-text')
    assert.match(textBody, /\bmin-width\s*:\s*0\b/)
    assert.match(textBody, /\bwhite-space\s*:\s*normal\b/)
    assert.match(textBody, /\boverflow-wrap\s*:\s*anywhere\b/)
    assert.match(textBody, /\bword-break\s*:\s*break-word\b/)

    const actionsBody = findRule('.notice-banner-actions')
    assert.match(actionsBody, /\bdisplay\s*:\s*flex\b/)
    assert.match(actionsBody, /\bflex-wrap\s*:\s*wrap\b/)
    assert.match(actionsBody, /\bmax-width\s*:\s*100%/)

    const actionsBtnBody = findRule('.notice-banner-actions .btn')
    assert.match(actionsBtnBody, /\bwhite-space\s*:\s*normal\b/)

    // Ensure .truncate utility remains intact for unrelated UI elements
    const truncateBody = findRule('.truncate')
    assert.match(truncateBody, /\btext-overflow\s*:\s*ellipsis\b/)
    assert.match(truncateBody, /\bwhite-space\s*:\s*nowrap\b/)

    // Ensure .hidden retains display: none !important and appears after .notice-banner-row
    const rowRuleIdx = rules.findIndex((r) => r.selectors.includes('.notice-banner-row'))
    const hiddenRuleIdx = rules.findIndex((r) => r.selectors.includes('.hidden'))
    assert.ok(hiddenRuleIdx >= 0, 'Expected CSS rule for ".hidden" in styles.css')
    assert.match(rules[hiddenRuleIdx].body, /\bdisplay\s*:\s*none\s*!important\b/)
    assert.ok(
      hiddenRuleIdx > rowRuleIdx,
      '.hidden should be declared after .notice-banner-row so hidden banners stay hidden'
    )
  })

  it('keeps form field focus indicators slim without stacking thick box-shadow and outline rings', () => {
    const rules = parseCssRuleBlocks(css)
    const findRule = (selector: string): string => {
      const rule = rules.find((r) => r.selectors.includes(selector))
      assert.ok(rule, `Expected CSS rule for "${selector}" in styles.css`)
      return rule.body
    }

    const assertNoBoxShadowRing = (body: string, label: string): void => {
      for (const match of body.matchAll(/\bbox-shadow\s*:\s*([^;]+)/g)) {
        assert.equal(
          match[1].trim(),
          'none',
          `${label} must not stack a box-shadow ring on top of :focus-visible outline`
        )
      }
    }

    for (const field of ['.input', '.select', '.textarea']) {
      const focusBody = findRule(`${field}:focus`)
      assert.match(focusBody, /\bborder-color\s*:\s*var\(--accent\)/, `${field}:focus should highlight border`)
      assertNoBoxShadowRing(focusBody, `${field}:focus`)

      const focusVisibleBody = findRule(`${field}:focus-visible`)
      const outlineMatch = focusVisibleBody.match(/\boutline\s*:\s*([0-9.]+)px\s+solid\b/)
      assert.ok(outlineMatch, `${field}:focus-visible must keep an explicit solid outline for accessibility`)
      assert.ok(
        Number(outlineMatch[1]) <= 1.5,
        `${field}:focus-visible outline (${outlineMatch[1]}px) must stay slim (<= 1.5px)`
      )
      assert.match(
        focusVisibleBody,
        /\boutline-offset\s*:\s*0(?:px)?\b/,
        `${field}:focus-visible should keep outline-offset: 0 so the ring stays tight`
      )
      assertNoBoxShadowRing(focusVisibleBody, `${field}:focus-visible`)
    }
  })

  it('uses h2.group-label headings for all eight section titles, preserves form label, and resets heading margin in CSS', () => {
    // No <span class="group-label"> should remain
    assert.doesNotMatch(html, /<span\b[^>]*\bclass="[^"]*\bgroup-label\b[^"]*"[^>]*>/)

    // Exactly 8 <h2 ... class="group-label"> section headings
    const h2Matches = [...html.matchAll(/<h2\b[^>]*\bclass="[^"]*\bgroup-label\b[^"]*"[^>]*>/g)]
    assert.equal(h2Matches.length, 8, 'Expected all 8 section titles to be rendered as h2.group-label')

    // Form label for #bc-paste-input must remain a <label>
    assert.match(html, /<label\b[^>]*\bclass="[^"]*\bgroup-label\b[^"]*"[^>]*\bfor="bc-paste-input"[^>]*>/)

    // #lib-count-label live region span must sit inside <h2 class="group-label"> so h2 role is not overridden
    assert.match(
      html,
      /<h2\b[^>]*\bclass="[^"]*\bgroup-label\b[^"]*"[^>]*>\s*<span\b[^>]*\bid="lib-count-label"[^>]*\brole="status"[^>]*\baria-live="polite"[^>]*\baria-atomic="true"[^>]*>[\s\S]*?<\/span>\s*<\/h2>/
    )
    assert.doesNotMatch(html, /<h2\b[^>]*\brole="status"[^>]*>/)

    // .group-label resets default h2 margin in styles.css
    const rules = parseCssRuleBlocks(css)
    const groupLabelRule = rules.find((r) => r.selectors.includes('.group-label'))
    assert.ok(groupLabelRule, 'Expected .group-label rule in styles.css')
    assert.match(groupLabelRule.body, /\bmargin\s*:\s*0(?:px)?\b/)
  })

  it('adds role="group" and valid aria-labelledby references to #mode-segmented and #theme-segmented', () => {
    const modeTag = html.match(/<div\b[^>]*\bid="mode-segmented"[^>]*>/)?.[0]
    assert.ok(modeTag, 'Expected #mode-segmented container')
    assert.match(modeTag, /\brole="group"/, '#mode-segmented must declare role="group"')
    const modeLabelId = modeTag.match(/\baria-labelledby="([^"]+)"/)?.[1]
    assert.ok(modeLabelId, '#mode-segmented must declare aria-labelledby')
    assert.match(
      html,
      new RegExp(`<h2\\b[^>]*\\bid="${modeLabelId}"[^>]*>`),
      `Expected heading #${modeLabelId} referenced by #mode-segmented`
    )

    const themeTag = html.match(/<div\b[^>]*\bid="theme-segmented"[^>]*>/)?.[0]
    assert.ok(themeTag, 'Expected #theme-segmented container')
    assert.match(themeTag, /\brole="group"/, '#theme-segmented must declare role="group"')
    const themeLabelId = themeTag.match(/\baria-labelledby="([^"]+)"/)?.[1]
    assert.ok(themeLabelId, '#theme-segmented must declare aria-labelledby')
    assert.match(
      html,
      new RegExp(`<\\w+\\b[^>]*\\bid="${themeLabelId}"[^>]*>`),
      `Expected label element #${themeLabelId} referenced by #theme-segmented`
    )
  })

  it('exposes and wires #set-persistent-action-toasts switch for WCAG 2.2 timing control', () => {
    const tag = html.match(/<input\b[^>]*\bid="set-persistent-action-toasts"[^>]*>/)?.[0]
    assert.ok(tag, 'Expected #set-persistent-action-toasts switch in index.html')
    assert.match(tag, /\btype="checkbox"/)
    assert.match(tag, /\brole="switch"/)
    assert.match(tag, /\baria-checked="(?:true|false)"/)

    const applyBody = extractFunctionBody(settingsTs, 'function applySettingsToControls(')
    assert.match(applyBody, /setSwitchChecked\(\s*['"]set-persistent-action-toasts['"]\s*,/)

    const marker = "$('set-persistent-action-toasts').addEventListener('change',"
    const startIdx = settingsTs.indexOf(marker)
    assert.ok(startIdx >= 0, 'Expected change listener for set-persistent-action-toasts in settingsController.ts')
    const listenerBody = extractFunctionBody(settingsTs.slice(startIdx), marker)
    assert.match(
      listenerBody,
      /\.setAttribute\(\s*['"]aria-checked['"]\s*,\s*[^)]*\.checked\s*\?\s*['"]true['"]\s*:\s*['"]false['"]\s*\)/
    )
  })

  it('meets WCAG 2.2 AA contrast minimums across light and dark CSS theme tokens', () => {
    interface RgbaColor {
      r: number
      g: number
      b: number
      a: number
    }

    const parseColor = (raw: string, tokenName: string): RgbaColor => {
      const value = raw.trim().toLowerCase()
      const hexMatch = value.match(/^#([0-9a-f]{3}|[0-9a-f]{6})$/)
      if (hexMatch) {
        const hex = hexMatch[1]
        if (hex.length === 3) {
          return {
            r: Number.parseInt(hex[0] + hex[0], 16),
            g: Number.parseInt(hex[1] + hex[1], 16),
            b: Number.parseInt(hex[2] + hex[2], 16),
            a: 1
          }
        }
        return {
          r: Number.parseInt(hex.slice(0, 2), 16),
          g: Number.parseInt(hex.slice(2, 4), 16),
          b: Number.parseInt(hex.slice(4, 6), 16),
          a: 1
        }
      }
      const rgbaMatch = value.match(
        /^rgba?\(\s*(\d+(?:\.\d+)?)\s*,\s*(\d+(?:\.\d+)?)\s*,\s*(\d+(?:\.\d+)?)(?:\s*,\s*(\d+(?:\.\d+)?))?\s*\)$/
      )
      if (rgbaMatch) {
        return {
          r: Number(rgbaMatch[1]),
          g: Number(rgbaMatch[2]),
          b: Number(rgbaMatch[3]),
          a: rgbaMatch[4] !== undefined ? Number(rgbaMatch[4]) : 1
        }
      }
      assert.fail(`Unsupported CSS color value "${raw}" for ${tokenName}`)
    }

    const compositeOver = (fg: RgbaColor, bg: RgbaColor): RgbaColor => {
      const a = Math.max(0, Math.min(1, fg.a))
      return {
        r: fg.r * a + bg.r * (1 - a),
        g: fg.g * a + bg.g * (1 - a),
        b: fg.b * a + bg.b * (1 - a),
        a: 1
      }
    }

    const relativeLuminance = (c: RgbaColor): number => {
      const linearize = (ch: number): number => {
        const s = ch / 255
        return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4
      }
      return 0.2126 * linearize(c.r) + 0.7152 * linearize(c.g) + 0.0722 * linearize(c.b)
    }

    const contrastRatio = (fg: RgbaColor, bg: RgbaColor): number => {
      const effFg = compositeOver(fg, bg)
      const l1 = relativeLuminance(effFg)
      const l2 = relativeLuminance(bg)
      const hi = Math.max(l1, l2)
      const lo = Math.min(l1, l2)
      return (hi + 0.05) / (lo + 0.05)
    }

    const parseCustomProps = (body: string): Record<string, string> => {
      const props: Record<string, string> = {}
      for (const match of body.matchAll(/(--[a-z0-9-]+)\s*:\s*([^;]+);/gi)) {
        props[match[1].trim()] = match[2].trim()
      }
      return props
    }

    const rules = parseCssRuleBlocks(css)
    const rootRule = rules.find((r) => r.selectors.includes(':root'))
    const darkAttrRule = rules.find((r) => r.selectors.includes('html[data-theme="dark"]'))
    const darkMediaRule = rules.find((r) => r.selectors.includes('html:not([data-theme="light"])'))
    assert.ok(rootRule, 'Expected :root token block in styles.css')
    assert.ok(darkAttrRule, 'Expected html[data-theme="dark"] token block in styles.css')
    assert.ok(darkMediaRule, 'Expected @media prefers-color-scheme dark token block in styles.css')

    const lightTokens = parseCustomProps(rootRule.body)
    const darkAttrTokens = parseCustomProps(darkAttrRule.body)
    const darkMediaTokens = parseCustomProps(darkMediaRule.body)

    assert.deepEqual(
      darkMediaTokens,
      darkAttrTokens,
      'html[data-theme="dark"] and @media (prefers-color-scheme: dark) token blocks must stay in sync'
    )

    const tokenColor = (tokens: Record<string, string>, name: string): RgbaColor => {
      const raw = tokens[name]
      assert.ok(raw, `Expected CSS custom property "${name}"`)
      return parseColor(raw, name)
    }

    const assertThemeContrast = (themeName: 'light' | 'dark', tokens: Record<string, string>): void => {
      const bg = tokenColor(tokens, '--bg')
      const surface = tokenColor(tokens, '--surface')
      const fill = tokenColor(tokens, '--fill')
      const segBg = tokenColor(tokens, '--seg-bg')
      const segActive = tokenColor(tokens, '--seg-active')

      const onSurface = (name: string): RgbaColor => compositeOver(tokenColor(tokens, name), surface)
      const onBg = (name: string): RgbaColor => compositeOver(tokenColor(tokens, name), bg)

      const textPairs: Array<[string, RgbaColor, RgbaColor]> = [
        ['--text on --bg', tokenColor(tokens, '--text'), bg],
        ['--text on --surface', tokenColor(tokens, '--text'), surface],
        ['--text on --seg-active', tokenColor(tokens, '--text'), segActive],
        ['--nav-text on --bg', tokenColor(tokens, '--nav-text'), bg],
        ['--muted on --bg', tokenColor(tokens, '--muted'), bg],
        ['--muted on --surface', tokenColor(tokens, '--muted'), surface],
        ['--muted on --fill', tokenColor(tokens, '--muted'), fill],
        ['--muted on --seg-bg', tokenColor(tokens, '--muted'), segBg],
        ['--fill-fg on --fill', tokenColor(tokens, '--fill-fg'), fill],
        ['--success-fg on --surface', tokenColor(tokens, '--success-fg'), surface],
        ['--success-fg on --bg', tokenColor(tokens, '--success-fg'), bg],
        ['--success-fg on --success-bg', tokenColor(tokens, '--success-fg'), onSurface('--success-bg')],
        ['--tint-blue-fg on --tint-blue-bg', tokenColor(tokens, '--tint-blue-fg'), onSurface('--tint-blue-bg')],
        ['--tint-indigo-fg on --tint-indigo-bg', tokenColor(tokens, '--tint-indigo-fg'), onSurface('--tint-indigo-bg')],
        ['--tint-teal-fg on --tint-teal-bg', tokenColor(tokens, '--tint-teal-fg'), onSurface('--tint-teal-bg')],
        ['--tint-amber-fg on --tint-amber-bg', tokenColor(tokens, '--tint-amber-fg'), onSurface('--tint-amber-bg')],
        ['--tint-gray-fg on --tint-gray-bg', tokenColor(tokens, '--tint-gray-fg'), onSurface('--tint-gray-bg')],
        ['--tint-green-fg on --tint-green-bg', tokenColor(tokens, '--tint-green-fg'), onSurface('--tint-green-bg')],
        ['--tint-red-fg on --tint-red-bg', tokenColor(tokens, '--tint-red-fg'), onSurface('--tint-red-bg')]
      ]

      if (themeName === 'light') {
        textPairs.push(
          ['--accent on --bg', tokenColor(tokens, '--accent'), bg],
          ['--accent on --surface', tokenColor(tokens, '--accent'), surface],
          ['--accent on --accent-soft (over --surface)', tokenColor(tokens, '--accent'), onSurface('--accent-soft')],
          ['--accent on --accent-soft (over --bg)', tokenColor(tokens, '--accent'), onBg('--accent-soft')],
          ['--accent-contrast on --accent', tokenColor(tokens, '--accent-contrast'), tokenColor(tokens, '--accent')],
          [
            '--accent-contrast on --accent-hover',
            tokenColor(tokens, '--accent-contrast'),
            tokenColor(tokens, '--accent-hover')
          ],
          ['--danger on --surface', tokenColor(tokens, '--danger'), surface],
          ['--danger on --danger-bg', tokenColor(tokens, '--danger'), onSurface('--danger-bg')]
        )
      } else {
        // Dark mode keeps Apple standard #0a84ff / #ff453a with white button text for palette consistency.
        assert.equal(tokens['--accent-contrast'], '#ffffff', 'dark: --accent-contrast should remain #ffffff')
        for (const [label, fg, bgColor] of [
          ['--accent-contrast on --accent', tokenColor(tokens, '--accent-contrast'), tokenColor(tokens, '--accent')],
          ['#ffffff on --danger', parseColor('#ffffff', '#ffffff'), tokenColor(tokens, '--danger')],
          ['--accent on --surface', tokenColor(tokens, '--accent'), surface],
          ['--danger on --surface', tokenColor(tokens, '--danger'), surface]
        ] as Array<[string, RgbaColor, RgbaColor]>) {
          const ratio = contrastRatio(fg, bgColor)
          assert.ok(ratio >= 3.0, `${themeName}: ${label} contrast ${ratio.toFixed(2)}:1 < 3.0:1`)
        }
      }

      for (const [label, fg, bgColor] of textPairs) {
        const ratio = contrastRatio(fg, bgColor)
        assert.ok(ratio >= 4.5, `${themeName}: ${label} contrast ${ratio.toFixed(2)}:1 < 4.5:1 (WCAG 2.2 SC 1.4.3)`)
      }
    }

    assertThemeContrast('light', lightTokens)
    assertThemeContrast('dark', { ...lightTokens, ...darkAttrTokens })
  })
})
