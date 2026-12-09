import { expect, test } from '@playwright/test'

// Each test starts from a clean window state: tabs, the active connection and column order live in the sidecar,
// so without this one test's filter/reorder leaks into the next.
async function resetUi(page) {
  await page.request.post('/api/ui-state', {
    data: {
      'dbdesk.tabs.v1': '{}',
      'dbdesk.openConnections': '[]',
      'dbdesk.activeConnection': '',
      'dbdesk.filterApply': 'one'
    }
  })
}

async function openPeople(page) {
  await resetUi(page)
  await page.goto('/')
  await expect(page.getByText('E2E SQLite').first()).toBeVisible({ timeout: 15_000 })
  await page.getByText('E2E SQLite').first().click()
  await expect(page.getByText('people', { exact: true }).first()).toBeVisible({ timeout: 15_000 })
  await page.getByText('people', { exact: true }).first().click()
  await expect(page.locator('th[data-col="name"]')).toBeVisible({ timeout: 15_000 })
}

test('a varchar filter is applied by the backend', async ({ page }) => {
  await openPeople(page)
  await expect(page.locator('tbody tr')).toHaveCount(4)

  await page.locator('button[title="Filter rows"]').click()
  await page.getByRole('combobox', { name: 'Filter column or raw SQL' }).selectOption('col:name')
  await page.getByPlaceholder('value').fill('ali')
  await page.getByRole('button', { name: 'Apply', exact: true }).click()

  await expect(page.locator('tbody tr')).toHaveCount(2)
  await expect(page.locator('tbody')).toContainText('Ali')
  await expect(page.locator('tbody')).toContainText('Alina')
  await expect(page.locator('tbody')).not.toContainText('Siti')
})

test('an IN filter matches any of its values', async ({ page }) => {
  await openPeople(page)
  await page.locator('button[title="Filter rows"]').click()
  await page.getByRole('combobox', { name: 'Filter column or raw SQL' }).selectOption('col:name')
  await page.getByTitle('Operator').selectOption('in')
  await page.getByPlaceholder('value1, value2, …').fill('Ali, Bob')
  await page.getByRole('button', { name: 'Apply', exact: true }).click()

  await expect(page.locator('tbody tr')).toHaveCount(2)
  await expect(page.locator('tbody')).toContainText('Ali')
  await expect(page.locator('tbody')).toContainText('Bob')
  await expect(page.locator('tbody')).not.toContainText('Siti')
})

test('the cell viewer names the column the user clicked after a reorder', async ({ page }) => {
  await openPeople(page)
  // The payload's order is id, name, reference_generated, created_on. Drag the reference column to the front so
  // the display index and the payload index disagree; the old code read data.columns[displayIndex].
  await page.locator('th[data-col="reference_generated"]').dragTo(page.locator('th[data-col="id"]'))
  await expect(page.locator('th[data-col]').first()).toHaveAttribute('data-col', 'reference_generated')

  await page.locator('tbody tr').first().locator('td').filter({ hasText: 'ref-a' }).first().dblclick()
  const viewer = page.locator('.dbd-dialog-veil')
  await expect(viewer).toBeVisible()
  await expect(viewer).toContainText('reference_generated')
  await expect(viewer).toContainText('ref-a')
  await expect(viewer).not.toContainText('created_on')
})

test('the timezone fields offer a searchable IANA list', async ({ page }) => {
  await resetUi(page)
  await page.goto('/')
  await expect(page.getByText('E2E SQLite').first()).toBeVisible({ timeout: 15_000 })
  await page.getByText('New connection').click()
  const zones = page.locator('input[list="dbdesk-timezones"]')
  await expect(zones).toHaveCount(2)
  await expect(page.locator('#dbdesk-timezones option[value="Asia/Kuala_Lumpur"]')).toHaveCount(1)
  await expect(zones.first()).toBeVisible()
})

test('the close-tab event closes the active tab, not the window', async ({ page }) => {
  await openPeople(page)
  await expect(page.getByRole('button', { name: 'Close tab' })).toBeVisible()
  await page.evaluate(() => window.dispatchEvent(new CustomEvent('dbdesk-close-tab')))
  await expect(page.locator('th[data-col="name"]')).toHaveCount(0)
})

test('typing smart quotes in a tunnel command stores straight quotes', async ({ page }) => {
  await resetUi(page)
  await page.goto('/')
  await expect(page.getByText('E2E SQLite').first()).toBeVisible({ timeout: 15_000 })
  await page.getByText('New connection').click()
  const command = page.locator('textarea[placeholder*="aws ssm start-session"]')
  await expect(command).toBeVisible({ timeout: 15_000 })
  await command.fill(`--parameters '{\u201chost\u201d:[\u201cdb\u201d],\u201cportNumber\u201d:[\u201c5432\u201d]}'`)
  await expect(command).toHaveValue(`--parameters '{"host":["db"],"portNumber":["5432"]}'`)
})

test('a connection bundle exports and imports, and clone gets its own id', async ({ page }) => {
  await resetUi(page)
  const before = await (await page.request.get('/api/connections')).json()
  const originalIds = before.connections.map((connection) => connection.id)

  const exported = await page.request.post('/api/connections/export', {
    data: { include_secrets: false }
  })
  expect(exported.ok()).toBeTruthy()
  const bundle = (await exported.json()).bundle
  expect(JSON.parse(bundle).format).toBe('dbdesk.connections')

  const preview = await page.request.post('/api/connections/import', {
    data: { bundle, preview: true }
  })
  expect(preview.ok()).toBeTruthy()
  expect((await preview.json()).count).toBe(originalIds.length)

  const imported = await page.request.post('/api/connections/import', { data: { bundle } })
  expect(imported.ok()).toBeTruthy()
  expect((await imported.json()).added).toBe(originalIds.length)

  const after = await (await page.request.get('/api/connections')).json()
  const extras = after.connections.filter((connection) => !originalIds.includes(connection.id))
  expect(extras).toHaveLength(originalIds.length)

  const clonedResponse = await page.request.post(`/api/connections/${originalIds[0]}/clone`)
  expect(clonedResponse.ok()).toBeTruthy()
  const cloned = (await clonedResponse.json()).connection
  expect(cloned.id).not.toBe(originalIds[0])
  expect(cloned.name).toContain('(copy)')

  for (const connection of extras) {
    await page.request.delete(`/api/connections/${connection.id}`)
  }
  await page.request.delete(`/api/connections/${cloned.id}`)
  const final = await (await page.request.get('/api/connections')).json()
  expect(final.connections.map((connection) => connection.id).sort()).toEqual(originalIds.slice().sort())
})

test('the legacy table CSV and Redis console routes are wired', async ({ page }) => {
  await resetUi(page)
  const list = await (await page.request.get('/api/connections')).json()
  const sqlite = list.connections.find((connection) => connection.kind === 'sqlite')

  const csvResponse = await page.request.get(
    `/api/connections/${sqlite.id}/table/csv?schema=main&table=people`
  )
  expect(csvResponse.ok()).toBeTruthy()
  const csv = await csvResponse.json()
  expect(csv.filename).toBe('main.people.csv')
  expect(csv.rows).toBe(4)
  expect(csv.truncated).toBe(false)
  expect(csv.csv.split('\n')[0]).toContain('name')
  expect(csv.csv).toContain('Ali')

  // The route exists and answers as a Redis route; a SQLite connection is refused, not 404'd.
  const redisResponse = await page.request.post('/api/redis/command', {
    data: { connection_id: sqlite.id, command: 'GET user:1', readonly: true }
  })
  expect(redisResponse.status()).toBe(400)
  expect((await redisResponse.json()).detail).toContain('Redis')

  // The pre-/ai/sql planner is still mounted; an empty question is a 400, not a missing route.
  const askResponse = await page.request.post('/api/ai/ask', { data: {} })
  expect(askResponse.status()).toBe(400)
})

test('settings is split into a searchable sidebar', async ({ page }) => {
  await resetUi(page)
  await page.goto('/')
  await page.locator('button[title^="Settings"]').click()
  const dialog = page.getByRole('dialog', { name: 'Settings' })
  await expect(dialog.getByRole('heading', { name: 'Preferences' })).toBeVisible()
  await expect(dialog.getByText('DB Desk for macOS')).toBeVisible()

  await dialog.getByRole('button', { name: 'Appearance', exact: true }).click()
  await expect(dialog.getByText('System follows the macOS Light/Dark setting.')).toBeVisible()
  await expect(dialog.getByText('DB Desk for macOS')).toHaveCount(0)

  await dialog.getByRole('button', { name: 'MCP server', exact: true }).click()
  await expect(dialog.getByText('Local agent access')).toBeVisible()

  await dialog.getByPlaceholder('Search').fill('backup')
  await expect(dialog.getByRole('button', { name: 'Backup & restore', exact: true })).toBeVisible()
  await expect(dialog.getByRole('button', { name: 'Appearance', exact: true })).toHaveCount(0)

  await dialog.getByRole('button', { name: 'Back to app' }).click()
  await expect(dialog).toHaveCount(0)
})

test('a filter survives closing its tab, and Clear forgets it', async ({ page }) => {
  await openPeople(page)
  await page.locator('button[title="Filter rows"]').click()
  await page.getByRole('combobox', { name: 'Filter column or raw SQL' }).selectOption('col:name')
  await page.getByPlaceholder('value').fill('ali')
  await page.getByRole('button', { name: 'Apply', exact: true }).click()
  await expect(page.locator('tbody tr')).toHaveCount(2)

  await page.getByRole('button', { name: 'Close tab' }).click()
  await expect(page.locator('th[data-col="name"]')).toHaveCount(0)
  await page.getByText('people', { exact: true }).first().click()
  await expect(page.locator('th[data-col="name"]')).toBeVisible({ timeout: 15_000 })
  await expect(page.locator('tbody tr')).toHaveCount(2, { timeout: 15_000 })
  await expect(page.locator('tbody')).not.toContainText('Siti')

  // Clear is the explicit "forget this filter" action: closing after it must reopen blank.
  await page.getByRole('button', { name: 'Clear', exact: true }).click()
  await expect(page.locator('tbody tr')).toHaveCount(4, { timeout: 15_000 })
  await page.getByRole('button', { name: 'Close tab' }).click()
  await page.getByText('people', { exact: true }).first().click()
  await expect(page.locator('th[data-col="name"]')).toBeVisible({ timeout: 15_000 })
  await expect(page.locator('tbody tr')).toHaveCount(4, { timeout: 15_000 })
})

test('a new filter row starts from the column of the row you clicked', async ({ page }) => {
  await openPeople(page)
  await page.locator('button[title="Filter rows"]').click()
  await page.getByRole('combobox', { name: 'Filter column or raw SQL' }).selectOption('col:id')
  await page.getByTitle('Operator').selectOption('eq')
  await page.getByPlaceholder('value').fill('1')
  await page.getByRole('button', { name: 'Apply', exact: true }).click()

  const columns = page.getByRole('combobox', { name: 'Filter column or raw SQL' })
  await expect(columns).toHaveCount(1)
  await page.getByTitle('Add filter').first().click()
  await expect(columns).toHaveCount(2)
  await expect(columns.nth(1)).toHaveValue('col:id')
  await expect(page.getByTitle('Operator').nth(1)).toHaveValue('eq')
})

test('Enter on one filter row applies only that row, and Apply all applies every row', async ({ page }) => {
  await openPeople(page)
  await page.locator('button[title="Filter rows"]').click()

  await page.getByRole('combobox', { name: 'Filter column or raw SQL' }).selectOption('col:id')
  await page.getByTitle('Operator').selectOption('eq')
  await page.getByPlaceholder('value').fill('1')
  await page.getByRole('button', { name: 'Apply', exact: true }).click()
  await expect(page.locator('tbody tr')).toHaveCount(1)

  await page.getByTitle('Add filter').first().click()
  const columns = page.getByRole('combobox', { name: 'Filter column or raw SQL' })
  await columns.nth(1).selectOption('col:name')
  await page.getByTitle('Operator').nth(1).selectOption('contains')
  await page.getByPlaceholder('value').nth(1).fill('ali')
  await page.getByPlaceholder('value').nth(1).press('Enter')

  await expect(page.getByText('1 active')).toBeVisible()
  await expect(page.locator('[data-filter-active="true"]')).toHaveCount(1)
  const checkboxes = page.getByTitle('Include this filter in WHERE')
  await expect(checkboxes.nth(0)).not.toBeChecked()
  await expect(checkboxes.nth(1)).toBeChecked()
  // Only the name row is in the WHERE: Ali and Alina, not just id = 1.
  await expect(page.locator('tbody tr')).toHaveCount(2)

  await page.getByRole('button', { name: 'Apply all' }).click()
  await expect(page.getByText('2 active')).toBeVisible()
  await expect(page.locator('[data-filter-active="true"]')).toHaveCount(2)
  await expect(checkboxes.nth(0)).toBeChecked()
  await expect(checkboxes.nth(1)).toBeChecked()
  // Both rows now: id = 1 AND name contains ali.
  await expect(page.locator('tbody tr')).toHaveCount(1)
  await expect(page.locator('tbody')).toContainText('Ali')
})

test('the filter Enter default can be changed to apply every row', async ({ page }) => {
  await openPeople(page)
  await page.locator('button[title="Filter rows"]').click()
  await page.getByRole('combobox', { name: 'Filter column or raw SQL' }).selectOption('col:name')
  await page.getByPlaceholder('value').fill('ali')
  await page.getByRole('button', { name: 'Apply', exact: true }).click()
  await page.getByTitle('Add filter').first().click()
  await page.getByRole('combobox', { name: 'Filter column or raw SQL' }).nth(1).selectOption('col:id')
  await page.getByTitle('Operator').nth(1).selectOption('eq')
  await page.getByPlaceholder('value').nth(1).fill('1')

  await page.getByRole('button', { name: 'Clear', exact: true }).click()
  await expect(page.getByText('0 active')).toBeVisible()

  await page.locator('button[title^="Settings"]').click()
  const dialog = page.getByRole('dialog', { name: 'Settings' })
  await dialog.getByLabel('Filter apply behaviour').selectOption('all')
  await dialog.getByRole('button', { name: 'Back to app' }).click()

  await page.getByPlaceholder('value').nth(1).press('Enter')
  await expect(page.getByText('2 active')).toBeVisible()
  const checkboxes = page.getByTitle('Include this filter in WHERE')
  await expect(checkboxes.nth(0)).toBeChecked()
  await expect(checkboxes.nth(1)).toBeChecked()
})
