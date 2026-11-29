import { expect, test } from '@playwright/test'
import {
  fixture,
  installLargeTreeFixture,
  treeControl,
  treeRow,
  type TreeExplorerControl,
} from '../harness/tree-fixture'
test('navigate and load a large hierarchy without losing context', async ({
  page,
}) => {
  await installLargeTreeFixture(page)
  await page.goto('/')
  await page.getByRole('button', { name: 'Scan' }).click()
  await expect(page.getByText('Scan results')).toBeVisible({
    timeout: 15_000,
  })

  const explorer = page.getByRole('treegrid')
  const details = page.getByTestId('explorer-details')
  const rootRow = treeRow(page, '/Users/demo')
  const hiddenRow = treeRow(page, fixture.hiddenPath)
  await expect(explorer).toBeVisible()
  await expect(
    page.getByRole('columnheader', { name: 'Name', exact: true }),
  ).toBeVisible()
  await expect(
    page.getByRole('columnheader', { name: 'Safety', exact: true }),
  ).toBeVisible()
  await expect(
    page.getByRole('columnheader', { name: 'Size', exact: true }),
  ).toBeVisible()
  await expect(
    page.getByRole('columnheader', { name: 'Cleanup est.', exact: true }),
  ).toBeVisible()
  await expect(rootRow).toBeVisible()
  const measuredRowBox = await rootRow.boundingBox()
  expect(measuredRowBox?.height).toBeGreaterThan(26)
  expect(measuredRowBox?.height).toBeLessThan(30)
  await expect(rootRow).toHaveAttribute('aria-expanded', 'true')
  await expect(rootRow.locator('.pb-permanent-warn')).toHaveCount(0)
  await expect(
    rootRow.getByRole('button', { name: /View receipt/ }),
  ).toHaveCount(0)
  await expect(
    rootRow.getByRole('button', { name: /^(Expand|Collapse) / }),
  ).toHaveCount(0)

  await rootRow.focus()
  await page.keyboard.press('ArrowRight')
  await expect(explorer.locator('tr[data-tree-path]').nth(1)).toBeFocused()

  const npmRow = treeRow(page, '/Users/demo/.npm')
  const treemap = page.getByTestId('results-treemap')
  await npmRow.locator('.pb-path').click()
  await expect(
    treemap.getByRole('button', { name: '.npm', exact: true }),
  ).toHaveAttribute('aria-current', 'location')
  await expect(page.getByTestId('results-statusbar')).toContainText(
    '0 selected',
  )
  await expect(page.getByTestId('app-blocking-loader')).toBeHidden()

  // The row-click treemap sync focuses the treemap; wait for it to settle
  // before moving the keyboard back to the Explorer row.
  await expect(
    treemap.getByRole('button', { name: 'Up one level' }),
  ).toBeFocused()

  // And: item details expose the focused row's full path from the keyboard.
  await expect(details.getByTestId('explorer-details-path')).toHaveText(
    '/Users/demo/.npm',
  )
  await npmRow.focus()
  await page.keyboard.press('F2')
  await expect(details).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(npmRow).toBeFocused()
  await npmRow.focus()
  await page.getByTestId('explorer-details-action').click()
  await expect(details).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(npmRow).toBeFocused()

  await rootRow.focus()
  await page.keyboard.press('Enter')
  await expect(
    treemap.getByRole('button', { name: 'demo', exact: true }),
  ).toHaveAttribute('aria-current', 'location')
  const counterControl = await treeControl(page)
  await counterControl.evaluate((value: TreeExplorerControl) => {
    value.resetCounters()
  })
  await npmRow.getByRole('button', { name: 'Expand .npm', exact: true }).click()
  const boundaryRow = treeRow(page, fixture.boundaryPath)
  await expect(boundaryRow).toBeVisible()
  const expandCounters = await counterControl.evaluate(
    (value: TreeExplorerControl) => value.snapshotCounters(),
  )
  expect(expandCounters.selectionView).toBe(0)
  expect(expandCounters.treeSelectionStatuses).toBeGreaterThan(0)
  await boundaryRow
    .getByRole('button', { name: 'Expand explorer-boundary', exact: true })
    .click()
  const leafRow = treeRow(page, `${fixture.boundaryPath}/item-000`)
  await expect(leafRow).toBeVisible()
  await expect(
    leafRow.getByRole('button', { name: /^(Expand|Collapse) / }),
  ).toHaveCount(0)
  await leafRow.focus()
  await expect(details.getByTestId('explorer-details-path')).toHaveText(
    `${fixture.boundaryPath}/item-000`,
  )
  await expect(
    details.getByRole('button', {
      name: `View receipt for ${fixture.boundaryPath}/item-000`,
      exact: true,
    }),
  ).toBeVisible()
  const item000Aria = Number(await leafRow.getAttribute('aria-rowindex'))
  const rowCount = Number(await explorer.getAttribute('aria-rowcount'))
  expect(rowCount).toBeGreaterThan(250)
  const rowHeight = measuredRowBox?.height ?? 0
  expect(rowHeight).toBeGreaterThan(26)

  await treemap
    .getByRole('button', {
      name: /^\/Users\/demo\/\.npm, .*open this folder$/,
    })
    .click()
  await treemap
    .getByRole('button', { name: /explorer-reveal-target.*open this folder/ })
    .click()
  const revealRow = treeRow(page, fixture.revealPath)
  await expect(revealRow).toBeVisible({ timeout: 5_000 })
  await expect(revealRow).toBeFocused()
  expect(Number(await revealRow.getAttribute('aria-rowindex'))).toBeGreaterThan(
    100,
  )
  await expect(revealRow).toBeFocused()

  const childIndex0 = item000Aria - 3
  const pageBoundaryItem = 100 - childIndex0
  const straddleLow = pageBoundaryItem - 1
  const straddleHigh = pageBoundaryItem
  const itemPath = (index: number): string =>
    `${fixture.boundaryPath}/item-${String(index).padStart(3, '0')}`
  const scrollToItem = async (itemIndex: number): Promise<void> => {
    await page.locator('.pb-results-table-scroll').evaluate(
      (element, top) => {
        element.scrollTop = top
        element.dispatchEvent(new Event('scroll', { bubbles: true }))
      },
      Math.max(0, (item000Aria - 2 + itemIndex - 2) * rowHeight),
    )
  }

  await scrollToItem(straddleLow - 2)
  const tableScroll = page.locator('.pb-results-table-scroll')
  await expect(tableScroll).toHaveAttribute('aria-busy', 'true')
  const straddleLowRow = treeRow(page, itemPath(straddleLow))
  const straddleHighRow = treeRow(page, itemPath(straddleHigh))
  await expect(straddleLowRow).toBeVisible({ timeout: 5_000 })
  await expect(straddleHighRow).toBeVisible({ timeout: 5_000 })
  await expect(page.locator('.pb-virtual-placeholder')).toHaveCount(0)

  await scrollToItem(88)
  const nestedRow = treeRow(page, fixture.nestedPath)
  await expect(nestedRow).toBeVisible()
  await nestedRow
    .getByRole('button', { name: 'Expand item-090', exact: true })
    .click()
  await expect(treeRow(page, fixture.nestedChildPath)).toBeVisible()

  await scrollToItem(straddleLow - 2)
  await expect(straddleLowRow).toBeVisible({ timeout: 5_000 })
  await straddleLowRow.focus()
  await page.keyboard.press('ArrowDown')
  await expect(straddleHighRow).toBeFocused()
  await page.keyboard.press('ArrowUp')
  await expect(straddleLowRow).toBeFocused()

  await page.keyboard.press('Home')
  await expect(rootRow).toBeFocused()
  await page.keyboard.press('End')
  const tailRow = treeRow(page, fixture.tailPath)
  await expect(tailRow).toBeFocused()
  await page.keyboard.press('ArrowRight')
  await expect(explorer).toHaveAttribute(
    'aria-rowcount',
    String(rowCount + 2),
    {
      timeout: 5_000,
    },
  )
  await expect(tailRow).toBeFocused({ timeout: 5_000 })
  await page.keyboard.press('ArrowRight')
  await expect(treeRow(page, fixture.tailChildPath)).toBeFocused({
    timeout: 5_000,
  })
  await page.keyboard.press('ArrowLeft')
  await expect(tailRow).toBeFocused()

  await page.getByRole('button', { name: 'Large', exact: true }).click()
  await page.getByRole('button', { name: 'All', exact: true }).click()
  await expect(boundaryRow).toBeVisible({ timeout: 5_000 })
  await expect(explorer).toHaveAttribute(
    'aria-rowcount',
    String(rowCount + 2),
    {
      timeout: 5_000,
    },
  )
  await tableScroll.focus()
  await expect(tableScroll).toBeFocused()
  await page.keyboard.press('End')
  await expect(treeRow(page, fixture.tailChildPath)).toBeFocused({
    timeout: 5_000,
  })

  await scrollToItem(319)
  await expect(hiddenRow).toBeVisible({ timeout: 5_000 })
  await hiddenRow.focus()
  await expect(details.getByTestId('explorer-details-reason')).toContainText(
    'View only: not a cleanup candidate.',
  )
  await expect(
    details.getByRole('button', { name: /View receipt/ }),
  ).toHaveCount(0)

  await page.getByRole('button', { name: 'Review first', exact: true }).click()
  await expect(page.getByRole('grid')).toBeVisible()
  const reviewListRow = page.locator(
    `tr[data-list-path="${fixture.contextChildPath}"]`,
  )
  await expect(reviewListRow).toBeVisible()
  await reviewListRow.focus()
  await expect(
    details.getByRole('button', {
      name: `Show ${fixture.contextChildPath} in tree`,
      exact: true,
    }),
  ).toBeVisible()
  await details
    .getByRole('button', {
      name: `Show ${fixture.contextChildPath} in tree`,
      exact: true,
    })
    .click()
  await expect(explorer).toBeVisible()
  await expect(treeRow(page, fixture.contextChildPath)).toBeVisible({
    timeout: 5_000,
  })
  await expect(treeRow(page, fixture.contextChildPath)).toBeFocused()
  const contextRow = treeRow(page, fixture.contextPath)
  await expect(contextRow).toBeVisible()
  await expect(contextRow.locator('.pb-safety')).toHaveText('Context')
  await expect(contextRow).toHaveAttribute(
    'aria-label',
    expect.stringContaining('Contains matching items'),
  )
  await contextRow.focus()
  await expect(details.getByTestId('explorer-details-reason')).toContainText(
    'Context ancestor.',
  )
  await expect(
    details.getByRole('button', {
      name: `View receipt for ${fixture.contextPath}`,
      exact: true,
    }),
  ).toBeVisible()
  await contextRow
    .getByRole('button', { name: 'Collapse explorer-context', exact: true })
    .click()
  await expect(treeRow(page, fixture.contextChildPath)).toHaveCount(0)
  await contextRow
    .getByRole('button', { name: 'Expand explorer-context', exact: true })
    .click()
  await expect(treeRow(page, fixture.contextChildPath)).toBeVisible()

  await page.getByRole('button', { name: 'Stale', exact: true }).click()
  await expect(page.getByRole('grid')).toBeVisible()
  await expect(page.getByText(/No results match this filter\./)).toBeVisible()
  await expect(page.getByTestId('results-table-pane')).toContainText('0–0 of 0')
  await page.getByRole('button', { name: 'Tree', exact: true }).click()
  await expect(explorer).toBeVisible()
  await expect(page.getByText(/No results match this filter/)).toBeVisible()
  await expect(page.getByText(/The scan root remains visible/)).toBeVisible()
  await expect(page.getByTestId('results-table-pane')).toContainText('0–0 of 0')
  await expect(explorer).toHaveAttribute('aria-rowcount', '2')
  await expect(rootRow).toBeVisible()

  await page.getByRole('button', { name: 'Safe to clean', exact: true }).click()
  await expect(page.getByRole('grid')).toBeVisible()
  await expect(
    page.locator(`tr[data-list-path="${fixture.boundaryPath}"]`),
  ).toBeVisible()
  await expect(page.getByTestId('safe-selection-bar')).toBeVisible()

  // Selecting all Safe to clean items via the table header checkbox selects
  // every matching item across all response pages, including rows scrolled in
  // past page 1.
  const selectAllSafe = page.getByRole('checkbox', {
    name: 'Select all matching Safe to clean results',
    exact: true,
  })
  await selectAllSafe.click()
  await expect(selectAllSafe).toBeChecked()
  await expect(page.getByTestId('results-statusbar')).not.toContainText(
    '0 selected',
  )

  // Scroll past the first 100-item response page in Safe to clean list view.
  const scrolledSafePath = itemPath(140)
  await tableScroll.evaluate((element, top) => {
    element.scrollTop = top
    element.dispatchEvent(new Event('scroll', { bubbles: true }))
  }, 145 * rowHeight)
  const scrolledSafeRow = page.locator(
    `tr[data-list-path="${scrolledSafePath}"]`,
  )
  await expect(scrolledSafeRow).toBeVisible({ timeout: 5_000 })
  await expect(scrolledSafeRow).toHaveAttribute('data-selected', 'true')
  await expect(scrolledSafeRow.getByRole('checkbox')).toBeChecked()

  // Scroll back to top, exclude one top-level Safe root, and verify select-all
  // becomes mixed while scrolled page-2 safe rows remain selected.
  await tableScroll.evaluate((element) => {
    element.scrollTop = 0
    element.dispatchEvent(new Event('scroll', { bubbles: true }))
  })
  const derivedDataSafeRow = page.locator(
    'tr[data-list-path="/Users/demo/Library/Developer/Xcode/DerivedData"]',
  )
  await expect(derivedDataSafeRow).toBeVisible()
  await derivedDataSafeRow.getByRole('checkbox').click()
  await expect(derivedDataSafeRow.getByRole('checkbox')).not.toBeChecked()
  await expect(selectAllSafe).toHaveAttribute('aria-checked', 'mixed')

  await tableScroll.evaluate((element, top) => {
    element.scrollTop = top
    element.dispatchEvent(new Event('scroll', { bubbles: true }))
  }, 145 * rowHeight)
  await expect(scrolledSafeRow).toBeVisible({ timeout: 5_000 })
  await expect(scrolledSafeRow.getByRole('checkbox')).toBeChecked()

  // Re-select all from mixed, then uncheck select-all to clear every page.
  await selectAllSafe.click()
  await expect(selectAllSafe).toBeChecked()
  await selectAllSafe.click()
  await expect(selectAllSafe).not.toBeChecked()
  await expect(page.getByTestId('results-statusbar')).toContainText(
    '0 selected',
  )
  await expect(scrolledSafeRow.getByRole('checkbox')).not.toBeChecked()
  await tableScroll.evaluate((element) => {
    element.scrollTop = 0
    element.dispatchEvent(new Event('scroll', { bubbles: true }))
  })

  const control = await treeControl(page)
  await control.evaluate((value: TreeExplorerControl) => {
    value.failNextTreePage = true
  })
  await page.getByRole('button', { name: 'Tree', exact: true }).click()
  await expect(page.getByRole('alert')).toContainText(
    'Synthetic Explorer page failure',
  )
  await expect(
    page.getByRole('button', { name: 'Retry Explorer' }),
  ).toBeVisible()
  await page.getByRole('button', { name: 'Retry Explorer' }).click()
  await expect(page.getByRole('alert')).toHaveCount(0)
  await expect(treeRow(page, fixture.boundaryPath)).toBeVisible()

  // Collapsing an ancestor of the active treemap folder keeps the ancestor
  // collapsed, re-roots the treemap to it, and keeps the selected cleanup
  // count and bytes unchanged.
  await leafRow
    .getByRole('checkbox', { name: 'Select item-000', exact: true })
    .click()
  const selectedStatus = page.locator('.pb-selected-count')
  await expect(selectedStatus).toContainText('1 selected')
  const selectedText = (await selectedStatus.textContent()) ?? ''
  expect(selectedText).toContain('1 selected')
  await boundaryRow.locator('.pb-path').click()
  await expect(
    treemap.getByRole('button', { name: 'explorer-boundary', exact: true }),
  ).toHaveAttribute('aria-current', 'location')
  await npmRow
    .getByRole('button', { name: 'Collapse .npm', exact: true })
    .click()
  await expect(npmRow).toHaveAttribute('aria-expanded', 'false')
  await expect(treeRow(page, fixture.boundaryPath)).toHaveCount(0)
  await expect(
    treemap.getByRole('button', { name: '.npm', exact: true }),
  ).toHaveAttribute('aria-current', 'location')
  await expect(
    treemap.getByRole('button', {
      name: /explorer-boundary.*open this folder/,
    }),
  ).toBeVisible()
  await expect(npmRow).toBeFocused()
  await expect(selectedStatus).toHaveText(selectedText)

  // A descendant treemap request that is still pending when its ancestor
  // collapses must be superseded, then discarded when it finally resolves.
  await npmRow.getByRole('button', { name: 'Expand .npm', exact: true }).click()
  await expect(boundaryRow).toBeVisible()
  const treemapControl = await treeControl(page)
  await treemapControl.evaluate((value: TreeExplorerControl) => {
    value.holdNextTreemap = true
  })
  let deliveredTreemapResponses = 0
  try {
    await boundaryRow.locator('.pb-path').click()
    await expect
      .poll(() =>
        treemapControl.evaluate(
          (value: TreeExplorerControl) => value.heldTreemapPath,
        ),
      )
      .toBe(fixture.boundaryPath)
    await npmRow
      .getByRole('button', { name: 'Collapse .npm', exact: true })
      .click()
    await expect(npmRow).toHaveAttribute('aria-expanded', 'false')
    await expect(treeRow(page, fixture.boundaryPath)).toHaveCount(0)
    await expect(
      treemap.getByRole('button', { name: '.npm', exact: true }),
    ).toHaveAttribute('aria-current', 'location')
    await expect(treemap.locator('.pb-treemap-canvas')).toHaveAttribute(
      'aria-busy',
      'false',
    )
    deliveredTreemapResponses = await treemapControl.evaluate(
      (value: TreeExplorerControl) => value.treemapResponses,
    )
  } finally {
    await treemapControl.evaluate((value: TreeExplorerControl) => {
      value.releaseTreemap()
    })
  }
  await expect
    .poll(() =>
      treemapControl.evaluate(
        (value: TreeExplorerControl) => value.treemapResponses,
      ),
    )
    .toBeGreaterThan(deliveredTreemapResponses)
  await expect(
    treemap.getByRole('button', { name: '.npm', exact: true }),
  ).toHaveAttribute('aria-current', 'location')
  await expect(npmRow).toHaveAttribute('aria-expanded', 'false')
  await expect(treeRow(page, fixture.boundaryPath)).toHaveCount(0)
  await expect(
    treemap.getByRole('button', {
      name: /explorer-boundary.*open this folder/,
    }),
  ).toBeVisible()
  await expect(npmRow).toBeFocused()
  await expect(selectedStatus).toHaveText(selectedText)
})
