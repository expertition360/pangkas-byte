import { expect, test } from '@playwright/test'

test('the foundation is ready for product development', async ({ page }) => {
  await page.goto('/foundation')

  await expect(
    page.getByRole('heading', { name: 'Application stack' }),
  ).toBeVisible()
  await expect(page.getByText('Effect TypeScript v4')).toBeVisible()

  await page.getByRole('link', { name: 'How to use' }).click()
  await expect(
    page.getByRole('heading', {
      name: 'Scan, review, clean, and restore.',
    }),
  ).toBeVisible()
})
