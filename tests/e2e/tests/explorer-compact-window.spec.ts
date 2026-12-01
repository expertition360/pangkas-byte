import { expect, test, type Page } from '@playwright/test'

interface ExplorerRange {
  from: number
  to: number
  total: number
}

async function readExplorerRange(page: Page): Promise<ExplorerRange> {
  const text = (await page.locator('.pb-results-range').textContent()) ?? ''
  const match = /^(\d+)–(\d+) of (\d+)/.exec(text.trim())
  if (match === null) {
    throw new Error(`Unexpected Explorer range text: ${text}`)
  }
  return {
    from: Number(match[1]),
    to: Number(match[2]),
    total: Number(match[3]),
  }
}

async function expandRow(page: Page, name: string): Promise<void> {
  await page
    .getByRole('button', { name: `Expand ${name}`, exact: true })
    .click()
}

test('fitting rows stay fully reported, painted, and selectable', async ({
  page,
  browser,
}) => {
  await page.setViewportSize({ width: 1440, height: 1000 })
  await page.goto('/')
  await page.getByRole('button', { name: 'Scan' }).click()
  await expect(page.getByText('Scan results')).toBeVisible({
    timeout: 15_000,
  })

  const explorer = page.getByRole('treegrid')
  const scroll = page.locator('.pb-results-table-scroll')
  await expect(explorer).toBeVisible()

  // When: a middle folder and its child folder are expanded.
  await expandRow(page, 'Xcode')
  await expect(
    page.locator(
      'tr[data-tree-path="/Users/demo/Library/Developer/Xcode/DerivedData"]',
    ),
  ).toBeVisible()
  await expandRow(page, 'DerivedData')
  const buildIndexRow = page.locator(
    'tr[data-tree-path="/Users/demo/Library/Developer/Xcode/DerivedData/build-index"]',
  )
  await expect(buildIndexRow).toBeVisible()

  // Then: every row fits in the scroller, so the painted scroll position is 0
  // and the reported range covers the whole window from the first row.
  await expect
    .poll(() => scroll.evaluate((element) => element.scrollTop))
    .toBe(0)
  const fits = await scroll.evaluate(
    (element) => element.scrollHeight <= element.clientHeight,
  )
  expect(fits).toBe(true)

  const range = await readExplorerRange(page)
  expect(range.from).toBe(1)
  expect(range.to).toBe(range.total)
  expect(range.total).toBe(7)

  // And: every painted data row sits inside the scroll viewport.
  const paintedRows = await page.locator('tr[data-tree-path]').count()
  expect(paintedRows).toBe(range.total + 1)
  const visiblePaths = await scroll.evaluate((element) => {
    const viewport = element.getBoundingClientRect()
    return [...element.querySelectorAll('tr[data-tree-path]')]
      .filter((row) => {
        const box = row.getBoundingClientRect()
        return box.top >= viewport.top - 1 && box.bottom <= viewport.bottom + 1
      })
      .map((row) => row.getAttribute('data-tree-path'))
  })
  expect(visiblePaths).toContain('/Users/demo/Movies')
  expect(visiblePaths).toContain(
    '/Users/demo/Library/Developer/Xcode/DerivedData',
  )
  expect(visiblePaths).toHaveLength(range.total + 1)

  // When: a middle folder takes focus from the keyboard.
  const rootRow = page.locator('tr[data-tree-path="/Users/demo"]')
  const derivedDataRow = page.locator(
    'tr[data-tree-path="/Users/demo/Library/Developer/Xcode/DerivedData"]',
  )
  await rootRow.focus()
  await page.keyboard.press('ArrowDown')
  await expect(
    page.locator('tr[data-tree-path="/Users/demo/Movies"]'),
  ).toBeFocused()
  await page.keyboard.press('ArrowDown')
  await expect(
    page.locator('tr[data-tree-path="/Users/demo/Library/Developer/Xcode"]'),
  ).toBeFocused()
  await page.keyboard.press('ArrowDown')
  await expect(derivedDataRow).toBeFocused()

  // Then: the reported range still starts at the first row.
  const afterFocus = await readExplorerRange(page)
  expect(afterFocus).toEqual(range)
  await expect
    .poll(() => scroll.evaluate((element) => element.scrollTop))
    .toBe(0)

  // When: the visible loaded window is selected.
  const windowSelection = page.getByRole('checkbox', {
    name: 'Select all visible loaded results',
    exact: true,
  })
  await windowSelection.click()
  await expect(windowSelection).toBeChecked()
  await expect(
    page
      .locator('tr[data-tree-path="/Users/demo/Movies"]')
      .getByRole('checkbox'),
  ).toHaveCount(0)
  await expect(
    page
      .locator('tr[data-tree-path="/Users/demo/Library/Developer/Xcode"]')
      .getByRole('checkbox'),
  ).toBeChecked()
  await expect(
    page.locator('tr[data-tree-path="/Users/demo/.npm"]').getByRole('checkbox'),
  ).toBeChecked()
  await expect(page.getByTestId('results-statusbar')).not.toContainText(
    '0 selected',
  )

  // When: the selection is cleared.
  await page.getByTestId('clear-selection').click()
  await expect(page.getByTestId('results-statusbar')).toContainText(
    '0 selected',
  )

  // Then: the reported range is unchanged.
  const afterClear = await readExplorerRange(page)
  expect(afterClear).toEqual(range)

  // When: an ancestor folder is selected and its included child is focused.
  await derivedDataRow.getByRole('checkbox').click()
  await expect(derivedDataRow.getByRole('checkbox')).toBeChecked()
  await buildIndexRow.focus()
  const details = page.getByTestId('explorer-details')
  await expect(details.getByTestId('explorer-details-inherited')).toContainText(
    'Included via DerivedData',
  )
  await page.evaluate(() => window.scrollTo(0, 0))

  // When: item details are opened with the explicit Details action.
  const readActionGeometry = () =>
    page.evaluate(() => {
      const button = document.querySelector(
        '[data-testid="explorer-details"] .pb-selection-parent-action',
      )
      const footer = document.querySelector(
        '[data-testid="results-cta-footer"]',
      )
      if (
        !(button instanceof HTMLElement) ||
        !(footer instanceof HTMLElement)
      ) {
        return null
      }
      const box = button.getBoundingClientRect()
      const footerBox = footer.getBoundingClientRect()
      return {
        top: box.top,
        bottom: box.bottom,
        height: box.height,
        footerTop: footerBox.top,
        viewportHeight: window.innerHeight,
      }
    })
  await page.getByTestId('explorer-details-action').click()
  await expect(details).toBeFocused()

  // Then: the parent action is pointer-sized and fully clear of the footer.
  const actionGeometry = await readActionGeometry()
  expect(actionGeometry).not.toBeNull()
  expect(actionGeometry?.height ?? 0).toBeGreaterThanOrEqual(24)
  expect(actionGeometry?.top ?? -1).toBeGreaterThanOrEqual(0)
  expect(
    actionGeometry?.bottom ?? Number.POSITIVE_INFINITY,
  ).toBeLessThanOrEqual((actionGeometry?.footerTop ?? 0) + 1)
  expect(
    actionGeometry?.bottom ?? Number.POSITIVE_INFINITY,
  ).toBeLessThanOrEqual(actionGeometry?.viewportHeight ?? 0)

  // When: Escape closes the details.
  await page.keyboard.press('Escape')

  // Then: focus returns to the included child row.
  await expect(buildIndexRow).toBeFocused()

  // When: the same Explorer opens on a coarse pointer.
  const origin = new URL(page.url()).origin
  const coarseContext = await browser.newContext({
    hasTouch: true,
    viewport: { width: 420, height: 900 },
  })
  try {
    const coarsePage = await coarseContext.newPage()
    await coarsePage.goto(`${origin}/`)
    await coarsePage.getByRole('button', { name: 'Scan' }).click()
    await expect(coarsePage.getByText('Scan results')).toBeVisible({
      timeout: 15_000,
    })
    await coarsePage
      .getByRole('button', { name: 'Expand Xcode', exact: true })
      .click()
    const coarseDerivedData = coarsePage.locator(
      'tr[data-tree-path="/Users/demo/Library/Developer/Xcode/DerivedData"]',
    )
    await expect(coarseDerivedData).toBeVisible({ timeout: 15_000 })
    await coarsePage
      .getByRole('button', { name: 'Expand DerivedData', exact: true })
      .click()
    const coarseBuildIndex = coarsePage.locator(
      'tr[data-tree-path="/Users/demo/Library/Developer/Xcode/DerivedData/build-index"]',
    )
    await expect(coarseBuildIndex).toBeVisible({ timeout: 15_000 })
    await coarseDerivedData.getByRole('checkbox').click()
    await expect(coarseDerivedData.getByRole('checkbox')).toBeChecked()
    await coarseBuildIndex.focus()

    // Then: the parent deselect action offers a coarse-sized hit target.
    const coarseAction = coarsePage
      .getByTestId('explorer-details')
      .getByRole('button', { name: 'Deselect parent' })
    await expect(coarseAction).toBeVisible()
    const coarseHeight = await coarseAction.evaluate(
      (element: HTMLElement) => element.getBoundingClientRect().height,
    )
    expect(coarseHeight).toBeGreaterThanOrEqual(44)
  } finally {
    await coarseContext.close()
  }
})
