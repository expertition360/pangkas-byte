import { expect, test } from '@playwright/test'

test('review receipts, clean safely, recover failures, and restore', async ({
  page,
}) => {
  await page.goto('/')

  // Given: the product chrome presents the responsive Pangkas Byte identity.
  const brand = page.getByRole('link', { name: 'Pangkas Byte home' })
  const brandLogo = brand.locator('img')
  const currentBrandAsset = () =>
    brandLogo.evaluate((element) => {
      if (!(element instanceof HTMLImageElement)) return ''
      if (!element.complete || element.naturalWidth === 0) return ''

      const currentSrc = element.currentSrc
      return currentSrc === ''
        ? ''
        : new URL(currentSrc, document.baseURI).pathname
    })

  await expect(brand).toBeVisible()
  await expect(brandLogo).toBeVisible()
  await expect.poll(currentBrandAsset).toContain('pangkas-byte-logo-on-light')

  await page.emulateMedia({ colorScheme: 'dark' })
  await expect.poll(currentBrandAsset).toContain('pangkas-byte-logo-on-dark')

  await page.setViewportSize({ width: 390, height: 844 })
  await expect.poll(currentBrandAsset).toContain('pangkas-byte-icon')

  await page.emulateMedia({ colorScheme: 'light' })
  await page.setViewportSize({ width: 1280, height: 844 })

  await expect(
    page.getByRole('link', {
      name: 'Built by Expertition360. Open expertition360.com',
    }),
  ).toHaveAttribute('href', 'https://expertition360.com')

  // When: the visitor opens the app guide.
  await page.getByRole('link', { name: 'How to use' }).click()

  // Then: the guide covers the complete safe-cleanup loop and macOS access.
  await expect(
    page.getByRole('heading', { name: 'Scan, review, clean, and restore.' }),
  ).toBeVisible()
  await expect(
    page.getByRole('heading', { name: 'Choose a location' }),
  ).toBeVisible()
  await expect(
    page.getByRole('heading', { name: 'Move items to Trash' }),
  ).toBeVisible()
  await expect(
    page.getByRole('heading', { name: 'Restore when needed' }),
  ).toBeVisible()
  await expect(page.getByText(/Full Disk Access/)).toBeVisible()

  // And: returning to Scan shows the target picker for the demo volume.
  await page.getByRole('link', { name: 'Scan', exact: true }).click()
  await expect(page.getByText('What should I look at?')).toBeVisible()

  // When: the visitor starts the demo scan.
  await page.getByRole('button', { name: 'Scan' }).click()
  const blockingLoader = page.getByTestId('app-blocking-loader')
  const scanningScreen = page.getByRole('region', {
    name: 'Scanning',
    exact: true,
  })
  await expect(scanningScreen).toBeVisible()
  await expect(blockingLoader).toBeHidden()
  await expect(page.locator('.app-shell-content')).not.toHaveAttribute('inert')
  const scanStatus = scanningScreen.locator('.pb-scan-stage')
  await expect(scanStatus).toBeVisible()
  await expect(scanStatus).toContainText(/Walking files|Finishing scan…/)
  await expect(scanningScreen.locator('.pb-stage-list')).toHaveCount(0)
  await expect(
    scanningScreen.getByRole('list', { name: 'Scan progress stages' }),
  ).toHaveCount(0)
  await expect(scanningScreen.getByTestId('scan-progress-fill')).toBeVisible()
  await expect(scanningScreen.locator('.pb-current-path')).toContainText(
    '/Users/demo',
  )
  await expect(scanningScreen.getByText(/entries seen/)).toBeVisible()
  await expect(scanningScreen.getByText(/counted so far/)).toBeVisible()
  await expect(scanningScreen.getByText(/elapsed/)).toBeVisible()
  const cancelScan = page.getByRole('button', {
    name: 'Cancel and keep partial results',
    exact: true,
  })
  await expect(cancelScan).toBeVisible()

  // When: the visitor cancels the demo scan.
  await cancelScan.click()
  await expect(
    page.getByRole('button', { name: 'Stopping…', exact: true }),
  ).toBeVisible()
  await expect(scanningScreen).toBeHidden({ timeout: 15_000 })

  // And: they open the guide after cancellation has settled, then return to Scan.
  await page.getByRole('link', { name: 'How to use' }).click()
  await expect(
    page.getByRole('heading', { name: 'Scan, review, clean, and restore.' }),
  ).toBeVisible()
  await page.getByRole('link', { name: 'Scan', exact: true }).click()

  // Then: the cancellation result appears with cleanup disabled.
  await expect(page.getByText('Scan results')).toBeVisible({
    timeout: 15_000,
  })
  await expect(page.getByText('What should I look at?')).toBeHidden()
  await expect(page.getByText(/Partial results:/)).toBeVisible()
  await expect(
    page.getByText('Cleanup is disabled for these partial results.'),
  ).toBeVisible()

  // When: they start a complete demo scan again from the results workspace.
  await page.getByRole('button', { name: 'Scan again', exact: true }).click()
  await expect(scanningScreen).toBeVisible()
  await expect(blockingLoader).toBeHidden()

  // And: the guide remains available while the scan continues in the background.
  await page.getByRole('link', { name: 'How to use' }).click()
  await expect(
    page.getByRole('heading', { name: 'Scan, review, clean, and restore.' }),
  ).toBeVisible()
  await page.getByRole('link', { name: 'Scan', exact: true }).click()
  await expect(page.getByText('Scan results')).toBeVisible({
    timeout: 15_000,
  })

  // And: the Explorer is a bounded treegrid anchored at the scan root.
  const explorer = page.getByRole('treegrid')
  await expect(explorer).toBeVisible()
  const rootRow = page.locator('tr[data-tree-path="/Users/demo"]')
  const details = page.getByTestId('explorer-details')
  await expect(rootRow).toHaveAttribute('aria-level', '1')
  await expect(rootRow).toHaveAttribute('data-selection-state', 'unselected')

  // And: expanding a folder reveals its direct children, not deeper rows.
  await page.getByRole('button', { name: 'Expand Xcode', exact: true }).click()
  await expect(
    page.getByRole('checkbox', { name: 'Select DerivedData', exact: true }),
  ).toBeVisible()
  await expect(
    page.getByRole('checkbox', { name: 'Select build-index', exact: true }),
  ).toHaveCount(0)
  await page
    .getByRole('button', { name: 'Expand DerivedData', exact: true })
    .click()
  await expect(
    page.getByRole('checkbox', { name: 'Select build-index', exact: true }),
  ).toBeVisible()
  await page.getByRole('button', { name: 'Expand .npm', exact: true }).click()
  const cacacheRow = page.locator(
    'tr[data-tree-path="/Users/demo/.npm/_cacache"]',
  )
  await expect(cacacheRow).toBeVisible()
  await cacacheRow.focus()
  await expect(
    details.getByRole('button', {
      name: 'View receipt for /Users/demo/.npm/_cacache',
      exact: true,
    }),
  ).toBeVisible()

  // And: the compact Safety column labels each tree row.
  await expect(
    page
      .locator('tr[data-testid="triage-row"] .pb-safety[data-state="safe"]')
      .first(),
  ).toBeVisible()
  await expect(
    page
      .locator('tr[data-testid="triage-row"] .pb-safety[data-state="review"]')
      .first(),
  ).toBeVisible()

  // And: Explorer rows are single-line with aligned Size and Cleanup columns.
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
  const derivedDataRow = page.locator(
    'tr[data-tree-path="/Users/demo/Library/Developer/Xcode/DerivedData"]',
  )
  const derivedDataRowBox = await derivedDataRow.boundingBox()
  expect(derivedDataRowBox?.height).toBeGreaterThan(26)
  expect(derivedDataRowBox?.height).toBeLessThan(30)
  const derivedDataCleanupEstimate =
    derivedDataRow.getByTestId('cleanup-estimate')
  await expect(derivedDataCleanupEstimate).toBeVisible()
  const derivedDataEstimateText = await derivedDataCleanupEstimate.textContent()
  if (
    derivedDataEstimateText === null ||
    derivedDataEstimateText.trim() === ''
  ) {
    throw new Error('The Explorer cleanup estimate must contain a value.')
  }

  // And: the hierarchy map opens in Baobab Rings view and toggles with Treemap.
  const treemap = page.getByTestId('results-treemap')
  await expect(treemap).toBeVisible()
  await expect(treemap.getByTestId('baobab-rings-chart')).toBeVisible()
  await expect(
    treemap.getByRole('button', { name: /Movies.*open this folder/ }),
  ).toBeVisible()
  await treemap.getByRole('button', { name: 'Treemap', exact: true }).click()
  await expect(treemap.getByTestId('baobab-rings-chart')).toHaveCount(0)
  await expect(
    treemap.getByRole('button', { name: /Movies.*open this folder/ }),
  ).toBeVisible()
  await treemap.getByRole('button', { name: 'Rings', exact: true }).click()
  await expect(treemap.getByTestId('baobab-rings-chart')).toBeVisible()
  await expect(treemap.getByText('Select items in Explorer')).toBeVisible()
  await expect(treemap.getByRole('button', { name: /^Select / })).toHaveCount(0)
  await expect(treemap.getByRole('button', { name: /^Deselect / })).toHaveCount(
    0,
  )

  // And: the TreeSize-familiar utility chrome keeps location and scan commands together.
  const commandbar = page.getByTestId('results-commandbar')
  await expect(commandbar).toBeVisible()
  await expect(commandbar.getByText('/Users/demo')).toBeVisible()
  await expect(
    commandbar.getByRole('button', { name: 'Scan again', exact: true }),
  ).toBeVisible()

  // And: the explorer table and treemap share one desktop workbench.
  const tablePane = page.getByTestId('results-table-pane')
  const treemapPane = page.getByTestId('results-treemap-pane')
  const desktopTableBox = await tablePane.boundingBox()
  const desktopTreemapBox = await treemapPane.boundingBox()
  if (desktopTableBox === null || desktopTreemapBox === null) {
    throw new Error('The desktop results panes must be measurable.')
  }
  expect(desktopTableBox.x).toBeLessThan(desktopTreemapBox.x)
  expect(Math.abs(desktopTableBox.y - desktopTreemapBox.y)).toBeLessThan(8)

  // And: Explorer uses a continuous bounded window instead of pagination.
  const explorerScroll = tablePane.locator('.pb-results-table-scroll')
  await expect(explorerScroll).toHaveCSS('overflow-y', 'auto')
  await expect(page.locator('.pb-pagination')).toHaveCount(0)
  await expect(explorerScroll.locator('table')).toHaveAttribute('aria-rowcount')

  // And: results do not force the page wider at desktop, tablet, or mobile widths.
  for (const width of [1280, 768, 390]) {
    await page.setViewportSize({ width, height: 844 })
    await expect
      .poll(() =>
        page.evaluate(
          () =>
            document.documentElement.scrollWidth <=
            document.documentElement.clientWidth,
        ),
      )
      .toBe(true)

    if (width < 1024) {
      const narrowTableBox = await tablePane.boundingBox()
      const narrowTreemapBox = await treemapPane.boundingBox()
      if (narrowTableBox === null || narrowTreemapBox === null) {
        throw new Error('The stacked results panes must be measurable.')
      }
      expect(narrowTableBox.y).toBeLessThan(narrowTreemapBox.y)
    }
    for (const colorScheme of ['light', 'dark'] as const) {
      await page.emulateMedia({ colorScheme })
      await page.evaluate(() => window.scrollTo(0, 0))
      await expect
        .poll(() =>
          page.getByTestId('results-cta-footer').evaluate((element) => {
            const bounds = element.getBoundingClientRect()
            return bounds.top >= 0 && bounds.bottom <= window.innerHeight
          }),
        )
        .toBe(true)
    }
  }
  await page.emulateMedia({ colorScheme: 'light' })
  await page.setViewportSize({ width: 1280, height: 844 })

  // When: they use the keyboard to drill into Movies and return to the root.
  const moviesFolder = treemap.getByRole('button', {
    name: /Movies.*review first.*open this folder/,
  })
  await moviesFolder.focus()
  await page.keyboard.press('Enter')
  await expect(
    treemap.getByRole('button', { name: 'Movies', exact: true }),
  ).toHaveAttribute('aria-current', 'location')
  const upOneLevel = treemap.getByRole('button', { name: 'Up one level' })
  await expect(upOneLevel).toBeFocused()
  await page.keyboard.press('Enter')

  // Then: the root location and nested folder are interactive again.
  await expect(
    treemap.getByRole('button', { name: 'demo', exact: true }),
  ).toHaveAttribute('aria-current', 'location')
  await expect(
    treemap.getByRole('button', { name: /Movies.*open this folder/ }),
  ).toBeVisible()
  await expect(
    treemap.getByRole('navigation', { name: 'Treemap location' }),
  ).toBeFocused()

  // And: treemap navigation reveals and focuses the same folder in Explorer.
  await moviesFolder.click()
  await expect(
    page.locator('tr[data-tree-path="/Users/demo/Movies"]'),
  ).toBeFocused()
  await page.getByRole('button', { name: 'Up one level' }).click()
  await expect(
    treemap.getByRole('button', { name: 'demo', exact: true }),
  ).toHaveAttribute('aria-current', 'location')

  // When: they select the visible loaded Explorer window.
  const pageSelection = page.getByRole('checkbox', {
    name: 'Select all visible loaded results',
    exact: true,
  })
  const resultsStatusbar = page.getByTestId('results-statusbar')
  await pageSelection.click()
  await expect(pageSelection).toBeChecked()
  await expect(resultsStatusbar).not.toContainText('0 selected')
  await page.getByTestId('clear-selection').click()
  await expect(pageSelection).not.toBeChecked()
  await expect(resultsStatusbar).toContainText('0 selected')

  // When: they select all matching safe results.
  await page.getByRole('button', { name: 'Safe to clean', exact: true }).click()
  await expect(page.getByRole('grid')).toBeVisible()
  await expect(
    page.locator(
      'tr[data-list-path="/Users/demo/Library/Developer/Xcode/DerivedData"]',
    ),
  ).toBeVisible()
  await expect(
    page.locator('tr[data-list-path="/Users/demo/.npm/_cacache"]'),
  ).toBeVisible()
  await expect(
    page.getByRole('button', {
      name: 'Select all matching',
      exact: true,
    }),
  ).toBeVisible()
  await page.getByTestId('select-all-matching').click()
  await expect(
    page.getByText('Across all pages: Safe to clean', { exact: true }),
  ).toBeVisible()
  await expect(resultsStatusbar).not.toContainText('0 selected')
  const frozenSelectionStatus = await resultsStatusbar.textContent()
  if (frozenSelectionStatus === null) {
    throw new Error('The frozen selection status must contain a value.')
  }
  await page.getByRole('button', { name: 'All', exact: true }).click()
  await expect(page.getByRole('treegrid')).toBeVisible()
  await expect(
    page.getByText('Across all pages: Safe to clean', { exact: true }),
  ).toBeVisible()
  await expect(resultsStatusbar).toHaveText(frozenSelectionStatus)

  // When: they clear the cleanup selection.
  await page.getByTestId('clear-selection').click()
  await expect(resultsStatusbar).toContainText('0 selected')

  // When: they select a safe ancestor and inspect its nested cleanup item.
  const derivedDataCheckbox = derivedDataRow.getByRole('checkbox')
  await derivedDataCheckbox.click()
  await expect(derivedDataCheckbox).toBeChecked()
  await expect(resultsStatusbar).toContainText('1 selected')
  await expect(resultsStatusbar).toContainText('estimated cleanup')
  await expect(resultsStatusbar).toContainText(derivedDataEstimateText.trim())
  await expect(
    treemap
      .locator('.pb-treemap-cell--selected')
      .filter({ hasText: 'DerivedData' }),
  ).toHaveCount(1)

  const includedNestedCheckbox = page.getByRole('checkbox', {
    name: 'build-index is included via DerivedData',
    exact: true,
  })
  await expect(includedNestedCheckbox).toBeChecked()
  await expect(includedNestedCheckbox).toBeDisabled()
  const buildIndexRow = page.locator(
    'tr[data-tree-path="/Users/demo/Library/Developer/Xcode/DerivedData/build-index"]',
  )
  await buildIndexRow.focus()
  await expect(details.getByTestId('explorer-details-inherited')).toContainText(
    'Included via DerivedData',
  )
  await expect(
    page.getByText(
      /Selected folders include all their contents, including items hidden by filters/,
    ),
  ).toBeVisible()

  // Then: the focused item details offer a direct action to deselect its ancestor.
  await details.getByRole('button', { name: 'Deselect parent' }).click()
  await expect(derivedDataCheckbox).not.toBeChecked()
  await expect(resultsStatusbar).toContainText('0 selected')
  await expect(
    page.getByRole('checkbox', { name: 'Select build-index', exact: true }),
  ).toBeEnabled()

  // And: selecting only a descendant leaves its parent mixed.
  const buildIndexCheckbox = page
    .locator(
      'tr[data-tree-path="/Users/demo/Library/Developer/Xcode/DerivedData/build-index"]',
    )
    .getByRole('checkbox')
  await buildIndexCheckbox.click()
  await expect(buildIndexCheckbox).toBeChecked()
  await expect(
    page.locator(
      'tr[data-tree-path="/Users/demo/Library/Developer/Xcode/DerivedData"]',
    ),
  ).toHaveAttribute('data-selection-state', 'mixed')
  await expect(derivedDataCheckbox).toHaveAttribute('aria-checked', 'mixed')

  // When: they select the ancestor again.
  await derivedDataCheckbox.click()

  // Then: the ancestor is the only non-overlapping cleanup root.
  await expect(derivedDataCheckbox).toBeChecked()
  const includedNestedCheckboxAfterReselect = page.getByRole('checkbox', {
    name: 'build-index is included via DerivedData',
    exact: true,
  })
  await expect(includedNestedCheckboxAfterReselect).toBeChecked()
  await expect(resultsStatusbar).toContainText('1 selected')
  await expect(resultsStatusbar).toContainText(derivedDataEstimateText.trim())

  // When: the npm receipt is opened from the focused item details.
  await cacacheRow.focus()
  const npmReceipt = details.getByRole('button', {
    name: 'View receipt for /Users/demo/.npm/_cacache',
    exact: true,
  })
  await expect(npmReceipt).toBeVisible()
  await npmReceipt.focus()
  await page.keyboard.press('Enter')

  // Then: the dialog exposes the full path and cost, and Escape restores focus.
  const receiptDialog = page.getByRole('dialog', { name: 'Item receipt' })
  await expect(receiptDialog).toBeVisible()
  await expect(
    receiptDialog.getByText('/Users/demo/.npm/_cacache'),
  ).toBeVisible()
  await expect(receiptDialog.getByText(/Deletion cost:/)).toBeVisible()
  await expect(
    receiptDialog.getByRole('button', { name: 'Close receipt' }),
  ).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(receiptDialog).toBeHidden()
  await expect(npmReceipt).toBeFocused()

  // When: they also select the npm cache item and open review.
  await page
    .getByRole('checkbox', { name: 'Select _cacache', exact: true })
    .click()
  await page.getByRole('button', { name: /Review cleanup/ }).click()

  // Then: the review groups the batch and uses estimated cleanup bytes.
  await expect(page.getByText(/Clean \d+ items/)).toBeVisible()
  await expect(page.getByTestId('review-cost')).toContainText(
    'estimated cleanup',
  )
  const reviewCost = page.getByTestId('review-cost')
  const reviewCostBeforeScroll = await reviewCost.textContent()
  const reviewItemsScroll = page.getByTestId('review-items-scroll')
  await expect(reviewItemsScroll).toHaveCSS('overflow-y', 'auto')
  await expect(page.locator('.pb-pagination')).toHaveCount(0)
  await reviewItemsScroll.evaluate((element) => {
    element.scrollTop = element.scrollHeight
    element.dispatchEvent(new Event('scroll', { bubbles: true }))
  })
  await expect(reviewCost).toHaveText(reviewCostBeforeScroll ?? '')
  await reviewItemsScroll.focus()
  await page.keyboard.press('End')
  await expect(reviewItemsScroll).toBeFocused()
  await expect(reviewCost).toHaveText(reviewCostBeforeScroll ?? '')
  await page.keyboard.press('Home')
  await expect(reviewItemsScroll).toBeFocused()
  await expect(reviewCost).toHaveText(reviewCostBeforeScroll ?? '')

  // When: they confirm moving the batch to Trash.
  await page.getByRole('button', { name: /Move \d+ items to Trash/ }).click()

  // Then: the Cleanup receipt states items were moved rather than erased.
  await expect(
    page.getByRole('region', { name: 'Cleanup receipt' }),
  ).toBeVisible()
  await expect(page.getByText(/moved to Trash, not erased/i)).toBeVisible()
  await expect(
    page.getByRole('button', { name: 'View refreshed results' }),
  ).toBeVisible({ timeout: 15_000 })
  await page.getByRole('button', { name: 'View refreshed results' }).click()

  // When: a Review-first row is selected directly for cleanup review.
  await page
    .getByRole('button', { name: 'Expand Downloads', exact: true })
    .click()
  const reviewRow = page.getByRole('row', { name: /old-installers/ })
  await reviewRow
    .getByRole('checkbox', { name: 'Select old-installers' })
    .click()
  await page.getByRole('button', { name: 'Review cleanup' }).click()

  // Then: the mixed-safety review is visibly Trash-only.
  await expect(page.getByText('Review-first items are included.')).toBeVisible()
  await expect(
    page.getByRole('checkbox', {
      name: /Delete permanently instead of moving to Trash/,
    }),
  ).toHaveCount(0)

  // When: its deterministic demo Trash attempt fails.
  await page.getByRole('button', { name: 'Move 1 item to Trash' }).click()

  // Then: the Cleanup receipt keeps the demo failure visible and retryable.
  await expect(
    page.getByRole('region', { name: 'Cleanup receipt' }),
  ).toBeVisible()
  await expect(page.getByText(/demo file was busy/i)).toBeVisible()
  const retryFailed = page.getByRole('button', { name: 'Retry failed' })
  await expect(retryFailed).toBeEnabled({ timeout: 15_000 })
  await retryFailed.click()
  await expect(page.getByText(/1 of 1 items moved to Trash/i)).toBeVisible()

  // When: they choose restore last cleanup.
  const restore = page.getByRole('button', { name: 'Restore last cleanup' })
  await expect(restore).toBeEnabled({ timeout: 15_000 })
  await restore.click()

  // Then: the report states the exact restore result.
  await expect(page.getByText('1 item restored from Trash.')).toBeVisible()

  // And: a fresh full-target rescan exposes the restored item.
  const refreshed = page.getByRole('button', {
    name: 'View refreshed results',
  })
  await expect(refreshed).toBeVisible({ timeout: 15_000 })
  await refreshed.click()
  await page
    .getByRole('button', { name: 'Expand Downloads', exact: true })
    .click()
  await expect(page.getByRole('row', { name: /old-installers/ })).toBeVisible()

  // When: they start the same target again without reloading the application.
  await page.evaluate(() => {
    document.documentElement.dataset.pangkasByteE2e = 'still-mounted'
  })
  await page.getByRole('button', { name: 'Scan again', exact: true }).click()

  // Then: the new scan completes and the existing browser document remains.
  await expect(page.getByText('Scan results')).toBeVisible({
    timeout: 15_000,
  })
  await expect
    .poll(() =>
      page.evaluate(() => document.documentElement.dataset.pangkasByteE2e),
    )
    .toBe('still-mounted')

  // When: they return to the start from results.
  await page.getByRole('button', { name: 'Back to start', exact: true }).click()

  // Then: the target picker is ready without a document reload.
  await expect(page.getByText('What should I look at?')).toBeVisible()
  await expect(
    page.getByRole('button', { name: 'Scan', exact: true }),
  ).toBeEnabled()
  await expect
    .poll(() =>
      page.evaluate(() => document.documentElement.dataset.pangkasByteE2e),
    )
    .toBe('still-mounted')
})
