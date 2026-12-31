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
  const mainTsPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/main.ts')
  const cssPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/styles.css')

  const html = fs.readFileSync(htmlPath, 'utf8')
  const mainTs = fs.readFileSync(mainTsPath, 'utf8')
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
    const helperBody = extractFunctionBody(mainTs, 'function setSwitchChecked(')
    assert.match(helperBody, /\.checked\s*=\s*checked/, 'setSwitchChecked should update .checked')
    assert.match(
      helperBody,
      /\.setAttribute\(\s*['"]aria-checked['"]\s*,\s*checked\s*\?\s*['"]true['"]\s*:\s*['"]false['"]\s*\)/,
      'setSwitchChecked should sync aria-checked'
    )

    const applyBody = extractFunctionBody(mainTs, 'function applySettingsToControls(')
    for (const id of SWITCH_IDS) {
      assert.match(
        applyBody,
        new RegExp(`setSwitchChecked\\(\\s*['"]${id}['"]\\s*,`),
        `applySettingsToControls should sync ${id} via setSwitchChecked`
      )
    }
  })

  it('updates aria-checked inside each switch change listener in main.ts', () => {
    for (const id of SWITCH_IDS) {
      const marker = `$('${id}').addEventListener('change',`
      const startIdx = mainTs.indexOf(marker)
      assert.ok(startIdx >= 0, `Expected change listener for ${id} in sidepanel/main.ts`)
      const listenerBody = extractFunctionBody(mainTs.slice(startIdx), marker)
      assert.match(
        listenerBody,
        /\.setAttribute\(\s*['"]aria-checked['"]\s*,\s*[^)]*\.checked\s*\?\s*['"]true['"]\s*:\s*['"]false['"]\s*\)/,
        `change listener for ${id} should update aria-checked`
      )
    }
  })

  it('renders sibling label.file-row-main and button.row-remove-btn inside div.file-row without nesting button in label', () => {
    const renderBody = extractFunctionBody(mainTs, 'function renderFileList(')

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
})
