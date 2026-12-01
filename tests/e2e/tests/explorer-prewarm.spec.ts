import { expect, test, type JSHandle, type Page } from '@playwright/test'
import {
  fixture,
  installLargeTreeFixture,
  treeControl,
  treeRow,
  type TreeExplorerControl,
  type TreeExplorerCounters,
} from '../harness/tree-fixture'

async function readCounters(
  control: JSHandle<TreeExplorerControl>,
): Promise<TreeExplorerCounters> {
  return control.evaluate((value: TreeExplorerControl) =>
    value.snapshotCounters(),
  )
}

/** Wait until no new worker tree request has been issued for 300ms. */
async function settleCounters(
  page: Page,
  control: JSHandle<TreeExplorerControl>,
): Promise<TreeExplorerCounters> {
  const deadline = Date.now() + 20_000
  let last = await readCounters(control)
  while (Date.now() < deadline) {
    await page.waitForTimeout(300)
    const next = await readCounters(control)
    if (JSON.stringify(next) === JSON.stringify(last)) return next
    last = next
  }
  return last
}

async function openLargeScan(page: Page, url: string): Promise<void> {
  await page.goto(url)
  await page.getByRole('button', { name: 'Scan' }).click()
  await expect(page.getByText('Scan results')).toBeVisible({
    timeout: 15_000,
  })
}

test('prefetched Explorer branches stay warm without blocking browsing', async ({
  page,
  browser,
}) => {
  await installLargeTreeFixture(page)
  await openLargeScan(page, '/')
  const origin = new URL(page.url()).origin

  const explorer = page.getByRole('treegrid')
  const loader = page.getByTestId('app-blocking-loader')
  await expect(explorer).toBeVisible()
  const control = await treeControl(page)

  // Then: the initial warmup is real and bounded, not a full-tree crawl.
  await expect
    .poll(async () => (await readCounters(control)).treeChildren, {
      timeout: 15_000,
    })
    .toBeGreaterThan(0)
  const initial = await settleCounters(page, control)
  expect(initial.treeChildren).toBeGreaterThanOrEqual(1)
  expect(initial.treeChildren).toBeLessThanOrEqual(16)
  expect(initial.treeReveal).toBeLessThanOrEqual(16)

  // And: desktop rows stay compact single-line rows.
  const desktopRow = explorer.locator('tr[data-tree-path]').nth(1)
  await expect(desktopRow).toBeVisible()
  const desktopHeight = (await desktopRow.boundingBox())?.height ?? 0
  expect(desktopHeight).toBeGreaterThan(26)
  expect(desktopHeight).toBeLessThan(30)
  await expect(loader).toBeHidden()

  // When: the largest visible folder is hovered and then expanded.
  const npmRow = treeRow(page, '/Users/demo/.npm')
  await expect(npmRow).toBeVisible()
  await npmRow.hover()
  await page.waitForTimeout(400)
  const warmed = await settleCounters(page, control)
  await page.waitForTimeout(300)
  await npmRow.getByRole('button', { name: 'Expand .npm', exact: true }).click()
  await expect(loader).toBeHidden()
  const boundaryRow = treeRow(page, fixture.boundaryPath)
  await expect(boundaryRow).toBeVisible({ timeout: 5_000 })

  // Then: the expand consumes the warmed branch without immutable page queries.
  const afterExpand = await settleCounters(page, control)
  expect(afterExpand.treeChildren).toBe(warmed.treeChildren)
  expect(afterExpand.treeReveal).toBe(warmed.treeReveal)

  // And: collapsing and reopening that folder adds no immutable page queries.
  await npmRow
    .getByRole('button', { name: 'Collapse .npm', exact: true })
    .click()
  await expect(loader).toBeHidden()
  await expect(boundaryRow).toBeHidden()
  await npmRow.getByRole('button', { name: 'Expand .npm', exact: true }).click()
  await expect(boundaryRow).toBeVisible({ timeout: 5_000 })
  const afterReopen = await settleCounters(page, control)
  expect(afterReopen.treeChildren).toBe(afterExpand.treeChildren)
  expect(afterReopen.treeReveal).toBe(afterExpand.treeReveal)

  // When: a folder that was neither warmed nor hovered is expanded.
  await boundaryRow
    .getByRole('button', { name: 'Expand explorer-boundary', exact: true })
    .click()
  await expect(loader).toBeHidden()
  await expect(treeRow(page, `${fixture.boundaryPath}/item-000`)).toBeVisible({
    timeout: 5_000,
  })

  // Then: the Explorer fetches that branch once and reuses it after collapse.
  const afterColdExpand = await settleCounters(page, control)
  expect(afterColdExpand.treeChildren).toBeGreaterThan(afterReopen.treeChildren)
  await boundaryRow
    .getByRole('button', { name: 'Collapse explorer-boundary', exact: true })
    .click()
  await expect(loader).toBeHidden()
  await boundaryRow
    .getByRole('button', { name: 'Expand explorer-boundary', exact: true })
    .click()
  await expect(treeRow(page, `${fixture.boundaryPath}/item-000`)).toBeVisible({
    timeout: 5_000,
  })
  const afterColdReopen = await settleCounters(page, control)
  expect(afterColdReopen.treeChildren).toBe(afterColdExpand.treeChildren)

  // When: the cleanup selection changes.
  const npmCheckbox = npmRow.getByRole('checkbox')
  await npmCheckbox.click()
  await expect(loader).toBeHidden()
  await expect(npmCheckbox).toBeChecked()
  await boundaryRow.focus()
  const details = page.getByTestId('explorer-details')
  await expect(details.getByTestId('explorer-details-inherited')).toContainText(
    /Included via (\/Users\/demo\/)?\.npm/,
  )

  // Then: immutable pages are untouched, and the parent action stays usable.
  const afterSelection = await settleCounters(page, control)
  expect(afterSelection.treeChildren).toBe(afterColdReopen.treeChildren)
  expect(afterSelection.treeReveal).toBe(afterColdReopen.treeReveal)
  await details.getByRole('button', { name: 'Deselect parent' }).click()
  await expect(loader).toBeHidden()
  await expect(npmCheckbox).not.toBeChecked()
  const afterDeselect = await settleCounters(page, control)
  expect(afterDeselect.treeChildren).toBe(afterSelection.treeChildren)
  expect(afterDeselect.treeReveal).toBe(afterSelection.treeReveal)

  // When: the same Explorer opens on a coarse pointer.
  const coarseContext = await browser.newContext({
    hasTouch: true,
    viewport: { width: 420, height: 900 },
  })
  try {
    await installLargeTreeFixture(coarseContext)
    const coarsePage = await coarseContext.newPage()
    await openLargeScan(coarsePage, `${origin}/`)
    const coarsePointer = await coarsePage.evaluate(
      () => window.matchMedia('(pointer: coarse)').matches,
    )
    expect(coarsePointer).toBe(true)
    const coarseRow = coarsePage.locator('tr[data-tree-path]').nth(1)
    await expect(coarseRow).toBeVisible({ timeout: 15_000 })
    const coarseHeight = (await coarseRow.boundingBox())?.height ?? 0
    expect(coarseHeight).toBeGreaterThan(42)
    expect(coarseHeight).toBeLessThan(46)
  } finally {
    await coarseContext.close()
  }

  // When: the same Explorer opens on a constrained low-end device (2 cores / 2 GiB).
  const lowEndContext = await browser.newContext({
    viewport: { width: 1024, height: 720 },
  })
  try {
    await lowEndContext.addInitScript(() => {
      Object.defineProperty(Navigator.prototype, 'hardwareConcurrency', {
        configurable: true,
        get: () => 2,
      })
      Object.defineProperty(Navigator.prototype, 'deviceMemory', {
        configurable: true,
        get: () => 2,
      })
    })
    await installLargeTreeFixture(lowEndContext)
    const lowEndPage = await lowEndContext.newPage()
    const lowEndErrors: string[] = []
    lowEndPage.on('pageerror', (error) => {
      lowEndErrors.push(error.message)
    })
    await openLargeScan(lowEndPage, `${origin}/`)

    const lowEndLoader = lowEndPage.getByTestId('app-blocking-loader')
    const lowEndControl = await treeControl(lowEndPage)
    await expect
      .poll(async () => (await readCounters(lowEndControl)).treeChildren, {
        timeout: 15_000,
      })
      .toBeGreaterThan(0)
    const lowEndInitial = await settleCounters(lowEndPage, lowEndControl)

    // Then: low-end initial warmup stays capped to root + 1 warmed folder without neighbor page churn.
    expect(lowEndInitial.treeChildren).toBeLessThanOrEqual(2)
    expect(lowEndInitial.treeWindow).toBeLessThanOrEqual(2)
    await expect(lowEndLoader).toBeHidden()

    // And: keyboard navigation and folder expansion stay responsive without horizontal page overflow.
    const lowEndNpmRow = treeRow(lowEndPage, '/Users/demo/.npm')
    await expect(lowEndNpmRow).toBeVisible()
    await lowEndNpmRow.focus()
    await lowEndPage.keyboard.press('ArrowRight')
    await expect(lowEndLoader).toBeHidden()
    const lowEndBoundary = treeRow(lowEndPage, fixture.boundaryPath)
    await expect(lowEndBoundary).toBeVisible({ timeout: 5_000 })
    await lowEndPage.keyboard.press('ArrowDown')
    await expect(lowEndPage.getByTestId('explorer-details')).toBeVisible()
    const horizontalOverflow = await lowEndPage.evaluate(
      () =>
        document.documentElement.scrollWidth -
        document.documentElement.clientWidth,
    )
    expect(horizontalOverflow).toBeLessThanOrEqual(1)
    expect(lowEndErrors).toEqual([])
  } finally {
    await lowEndContext.close()
  }
})
