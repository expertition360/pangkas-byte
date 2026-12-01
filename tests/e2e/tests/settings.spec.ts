import { expect, test } from '@playwright/test'

async function advancedInputs(page: import('@playwright/test').Page) {
  await page.getByText('Advanced thresholds').click()
  const stale = page.getByLabel('Stale after (days)')
  const large = page.getByLabel('Large line (MB)')
  return { stale, large }
}

test('presets and custom advanced thresholds remain truthful', async ({
  page,
}) => {
  await page.goto('/')
  await expect(page.getByText('What should I look at?')).toBeVisible()

  const homeTarget = page.getByRole('button', { name: /Home folder/ })
  await expect(homeTarget).toHaveAttribute('aria-pressed', 'true')

  const { stale, large } = await advancedInputs(page)
  await expect(stale).toHaveValue('90')
  await expect(page.getByTestId('preset-standard')).toHaveAttribute(
    'aria-pressed',
    'true',
  )
  await page.getByTestId('preset-deep').click()
  await expect(stale).toHaveValue('30')
  await expect(large).toHaveValue('25')
  await expect(page.getByTestId('preset-deep')).toHaveAttribute(
    'aria-pressed',
    'true',
  )
  await page.getByTestId('preset-quick').click()
  await expect(stale).toHaveValue('180')
  await expect(large).toHaveValue('500')

  await stale.fill('45')
  await large.fill('75')
  await expect(stale).toHaveValue('45')
  await expect(large).toHaveValue('75')
  for (const preset of ['quick', 'standard', 'deep']) {
    await expect(page.getByTestId(`preset-${preset}`)).toHaveAttribute(
      'aria-pressed',
      'false',
    )
  }
})
