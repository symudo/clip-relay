import * as assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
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
  })

  it('reflows both secret banners without clipping or horizontal overflow at 320px and 200% scaling in Playwright', (t) => {
    let hasPythonPlaywright = false
    try {
      execFileSync('python3', ['-c', 'import playwright.sync_api'], { stdio: 'ignore' })
      hasPythonPlaywright = true
    } catch {
      hasPythonPlaywright = false
    }

    if (!hasPythonPlaywright) {
      t.skip('Playwright is not installed in this environment')
      return
    }

    const script = `
import pathlib, sys
from playwright.sync_api import sync_playwright

html_path = pathlib.Path(sys.argv[1]).resolve()
file_url = html_path.as_uri()

PLAIN_WARNING = (
    '检测到 5 处敏感密钥（AWS_ACCESS_KEY_ID_PRODUCTION_SUPER_LONG_RULE_NAME, '
    'GitHub Personal Access Token, OpenAI API Key）'
)
SENSITIVE_WARNING = (
    '包含 3 个敏感文件（检测到 7 处密钥：STRIPE_LIVE_SECRET_KEY_UNBROKEN_TOKEN_EXAMPLE, '
    'Private Key PEM, Slack Bot Token）'
)

def verify_scenario(page, name, setup_js):
    page.set_viewport_size({'width': 320, 'height': 900})
    page.route('**/main.js', lambda route: route.abort())
    page.goto(file_url, wait_until='domcontentloaded')
    page.evaluate(
        """({ plainWarning, sensitiveWarning, setupJs }) => {
          for (const id of [
            'bc-paste-wrap',
            'plain-text-controls',
            'plain-text-secret-banner',
            'btn-undo-redact-plain-text',
            'sensitive-banner',
            'btn-redact-sensitive',
            'btn-undo-redact-sensitive',
            'btn-exclude-sensitive',
          ]) {
            const el = document.getElementById(id);
            if (el) el.classList.remove('hidden');
          }
          document.getElementById('plain-text-secret-text').textContent = plainWarning;
          document.getElementById('sensitive-text').textContent = sensitiveWarning;
          if (setupJs) eval(setupJs);
        }""",
        {'plainWarning': PLAIN_WARNING, 'sensitiveWarning': SENSITIVE_WARNING, 'setupJs': setup_js},
    )
    page.wait_for_timeout(50)

    metrics = page.evaluate("""() => {
      const checkBanner = (bannerId, textId, btnIds) => {
        const banner = document.getElementById(bannerId);
        const text = document.getElementById(textId);
        const cs = getComputedStyle(text);
        const bRect = banner.getBoundingClientRect();
        const tRect = text.getBoundingClientRect();
        const btns = btnIds.map((id) => {
          const el = document.getElementById(id);
          const r = el.getBoundingClientRect();
          return { id, left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height };
        });
        return {
          bannerId,
          bannerRect: { left: bRect.left, right: bRect.right, top: bRect.top, bottom: bRect.bottom, height: bRect.height },
          textRect: { left: tRect.left, right: tRect.right, top: tRect.top, bottom: tRect.bottom, height: tRect.height },
          textScrollWidth: text.scrollWidth,
          textClientWidth: text.clientWidth,
          whiteSpace: cs.whiteSpace,
          textOverflow: cs.textOverflow,
          btns,
        };
      };
      return {
        docScrollWidth: document.documentElement.scrollWidth,
        innerWidth: window.innerWidth,
        plain: checkBanner('plain-text-secret-banner', 'plain-text-secret-text', ['btn-redact-plain-text', 'btn-undo-redact-plain-text']),
        sensitive: checkBanner('sensitive-banner', 'sensitive-text', ['btn-redact-sensitive', 'btn-undo-redact-sensitive', 'btn-exclude-sensitive']),
      };
    }""")

    assert metrics['docScrollWidth'] <= metrics['innerWidth'], f"{name}: horizontal overflow {metrics['docScrollWidth']} > {metrics['innerWidth']}"
    for key in ('plain', 'sensitive'):
        b = metrics[key]
        assert b['bannerRect']['height'] > 0 and b['textRect']['height'] > 0, f"{name}: {b['bannerId']} hidden"
        assert b['textScrollWidth'] <= b['textClientWidth'] + 1, f"{name}: {b['bannerId']} text clipped"
        assert b['whiteSpace'] == 'normal', f"{name}: {b['bannerId']} whiteSpace={b['whiteSpace']}"
        assert b['textOverflow'] != 'ellipsis', f"{name}: {b['bannerId']} textOverflow={b['textOverflow']}"
        bRect = b['bannerRect']
        tRect = b['textRect']
        for btn in b['btns']:
            assert btn['width'] > 0 and btn['height'] > 0, f"{name}: {btn['id']} hidden"
            assert btn['left'] >= bRect['left'] - 1 and btn['right'] <= bRect['right'] + 1, f"{name}: {btn['id']} horizontal overflow"
            assert btn['top'] >= bRect['top'] - 1 and btn['bottom'] <= bRect['bottom'] + 1, f"{name}: {btn['id']} vertical overflow"
            overlap_tx = btn['left'] < tRect['right'] - 1 and tRect['left'] < btn['right'] - 1
            overlap_ty = btn['top'] < tRect['bottom'] - 1 and tRect['top'] < btn['bottom'] - 1
            assert not (overlap_tx and overlap_ty), f"{name}: {btn['id']} overlaps text"
        for i in range(len(b['btns'])):
            for j in range(i + 1, len(b['btns'])):
                a, c = b['btns'][i], b['btns'][j]
                overlap_x = a['left'] < c['right'] - 1 and c['left'] < a['right'] - 1
                overlap_y = a['top'] < c['bottom'] - 1 and c['top'] < a['bottom'] - 1
                assert not (overlap_x and overlap_y), f"{name}: buttons overlap ({a['id']}, {c['id']})"

with sync_playwright() as p:
    browser = p.chromium.launch(headless=True)
    page = browser.new_page()
    verify_scenario(page, '320px @ 100%', '')
    verify_scenario(page, '320px @ fontSize 200%', "document.documentElement.style.fontSize = '200%';")
    verify_scenario(page, '320px @ CSS zoom 200%', "document.documentElement.style.zoom = '2';")
    browser.close()
`

    execFileSync('python3', ['-c', script, htmlPath], { stdio: 'pipe' })
  })
})
