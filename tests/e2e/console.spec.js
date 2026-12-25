// Every control of the console, in order, against the server in tests/serve.rs.
const { test, expect } = require('@playwright/test');

test.describe.configure({ mode: 'serial' });
let page;
const problems = [];

test.beforeAll(async ({ browser }) => {
  page = await browser.newPage();
  page.on('pageerror', (e) => problems.push(e.message));
  page.on('console', (m) => m.type() === 'error' && problems.push(m.text()));
});
test.afterAll(async () => {
  await page.close();
  expect(problems.filter((p) => !p.includes('401'))).toEqual([]);
});
const flash = (t) => expect(page.getByText(t, { exact: false }).first()).toBeVisible();
const dialog = () => page.locator('#dialog');

test('sign in', async () => {
  await page.goto('/');
  await expect(page).toHaveURL(/signin/);
  await page.getByLabel('Password').fill('wrong');
  await page.getByRole('button', { name: 'Sign in' }).click();
  await flash('That password is not right');
  await page.getByLabel('Password').fill('open sesame');
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.getByRole('heading', { name: 'Overview' })).toBeVisible();
});

test('overview: pause, resume, compare, links', async () => {
  await expect(page.getByText('Dentist').first()).toBeVisible({ timeout: 15000 });
  await page.getByRole('button', { name: 'Pause all polling' }).click();
  await expect(page.getByRole('button', { name: 'Resume polling' })).toBeVisible();
  await expect(page.getByText('Paused').first()).toBeVisible();
  await page.getByRole('button', { name: 'Resume polling' }).click();
  await expect(page.getByRole('button', { name: 'Pause all polling' })).toBeVisible();
  await page.getByRole('button', { name: 'Run full comparison' }).click();
  // The page refreshes itself; no reload here.
  await expect(page.getByText(/last full comparison \d\d:\d\d, no repairs needed/)).toBeVisible({ timeout: 20000 });
  await page.getByRole('link', { name: 'Review invitations' }).click();
  await expect(page).toHaveURL(/invitations/);
  await page.getByRole('link', { name: 'Overview' }).click();
  await page.getByRole('link', { name: 'Manage sources' }).click();
  await expect(page).toHaveURL(/sources/);
});

test('sources: add, test, save, pause, remove', async () => {
  await page.getByRole('link', { name: 'Add source' }).or(page.getByRole('button', { name: 'Add source' })).click();
  await page.locator('select[name=type]').selectOption('feed');
  await page.getByRole('button', { name: 'Continue' }).click();
  await expect(page.getByText('customer calendar, copied one way')).toBeVisible();
  await expect(page.getByLabel('Start from')).toHaveValue(/^\d{4}-\d\d-\d\d$/);
  await page.getByLabel('Name').fill('Customer A');
  await page.getByLabel('Credentials').fill('t/feed');
  await page.getByLabel('Poll every').fill('10 seconds');
  await page.getByLabel('Category on the hub').fill('Customer A');
  // Call information belongs to "Time and title" only, and is on for a new source.
  await expect(page.getByLabel('Include call information')).toBeChecked();
  await page.getByText('Time only').click();
  await expect(page.getByLabel('Include call information')).toBeHidden();
  await page.getByRole('button', { name: 'Save' }).click();
  await flash('Source added');
  await page.getByRole('button', { name: 'Test connection' }).click();
  await flash('Connected to');
  await expect(async () => {
    await page.reload();
    await expect(page.getByText(/Last poll \d+ s ago/)).toBeVisible({ timeout: 500 });
  }).toPass({ timeout: 10000 });
  await expect(page.locator('input[name=write_back]')).toBeDisabled();
  await page.getByText('Full details').click();
  await page.getByLabel('Poll every').fill('3 seconds');
  await page.getByRole('button', { name: 'Save' }).click();
  await flash('shortest interval is 10 seconds');
  await page.getByLabel('Poll every').fill('15 minutes');
  await page.getByRole('button', { name: 'Save' }).click();
  await flash('Saved');
  await expect(page.getByText('In: full details')).toBeVisible();
  await page.getByText('Time and title', { exact: true }).click();
  await page.getByLabel('Include call information').check();
  await page.getByRole('button', { name: 'Save' }).click();
  await flash('Saved');
  await expect(page.getByText('In: time, title and call information')).toBeVisible();
  await page.getByText('Full details').click();
  await page.getByRole('button', { name: 'Save' }).click();
  await flash('Saved');
  // Title rules: add, reorder, see what matches, refuse a wrong one, save, delete.
  await page.getByRole('button', { name: 'Add title rule' }).click();
  const rule = (n) => page.getByRole('group', { name: `Title rule ${n}` });
  await rule(1).getByLabel('Title matches').fill('^Their\\s');
  await expect(rule(1).getByLabel('Category', { exact: true })).toBeHidden();
  await page.getByRole('button', { name: 'Add title rule' }).click();
  await rule(2).getByLabel('Action').selectOption('category');
  await rule(2).getByLabel('Title matches').fill('(');
  await rule(2).getByLabel('Category', { exact: true }).fill('Theirs');
  await page.getByRole('button', { name: 'Move rule 2 up' }).click();
  await expect(rule(1).getByLabel('Category', { exact: true })).toHaveValue('Theirs');
  await expect(rule(2).getByLabel('Title matches')).toHaveValue('^Their\\s');
  await page.getByRole('button', { name: 'Show what the rules match' }).click();
  await expect(page.locator('#matches')).toContainText('1 upcoming event matches');
  await expect(page.locator('#matches')).toContainText('not valid');
  await page.getByRole('button', { name: 'Save' }).click();
  await flash('Title rule 1: the pattern is not valid');
  await rule(1).getByLabel('Title matches').fill('event$');
  await page.getByRole('button', { name: 'Save' }).click();
  await flash('Saved');
  await expect(page.locator('#matches')).toContainText('Their event');
  await expect(rule(1).getByLabel('Title matches')).toHaveValue('event$');
  if (process.env.SHOTS) await page.locator('section[aria-label="Edit source"]').screenshot({ path: `${process.env.SHOTS}/rules.png` });
  await page.setViewportSize({ width: 390, height: 800 });
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
  await page.setViewportSize({ width: 1360, height: 900 });
  await page.getByRole('button', { name: 'Delete rule 1' }).click();
  await expect(rule(2)).toHaveCount(0);
  await page.getByRole('button', { name: 'Save' }).click();
  await flash('Saved');
  await page.getByRole('button', { name: 'Pause' }).click();
  await expect(page.getByText('❙❙ Paused').first()).toBeVisible();
  await page.getByRole('button', { name: 'Resume' }).click();
  await expect(page.getByRole('button', { name: 'Pause' })).toBeVisible();
  // The dialog can be left without consequences.
  await page.getByRole('button', { name: 'Remove' }).click();
  await expect(dialog()).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(dialog()).toBeHidden();
  await page.getByRole('button', { name: 'Remove' }).click();
  await dialog().getByRole('button', { name: /Remove/ }).click();
  await flash('being removed');
  await expect(async () => {
    await page.goto('/sources');
    await expect(page.getByRole('link', { name: 'Customer A' })).toHaveCount(0);
  }).toPass({ timeout: 15000 });
  // A row opens its source; the hub cannot be removed.
  await page.getByRole('row', { name: /CalDAV/ }).click();
  await expect(page.getByRole('heading', { name: 'hub' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Remove' })).toBeDisabled();
});

test('invitations: add, edit, dismiss a proposal', async () => {
  await page.getByRole('link', { name: 'Invitations' }).click();
  await expect(page.getByText('1 unanswered')).toBeVisible();
  const row = (n) => page.locator('.prop', { hasText: n });
  await row('Coffee').getByRole('button', { name: 'Add to calendar' }).click();
  await flash('Added to the calendar');
  await row('Tea').getByRole('button', { name: 'Dismiss' }).click();
  await flash('Proposal dismissed');
  await row('Lunch').getByRole('button', { name: 'Edit' }).click();
  await dialog().getByLabel('Title').fill('Long lunch');
  await dialog().getByLabel('Start').fill('12:00');
  await dialog().getByLabel('End').fill('11:00');
  await dialog().getByRole('button', { name: 'Add to calendar' }).click();
  await expect(dialog().getByText('end must be after the start')).toBeVisible();
  await dialog().getByLabel('End').fill('13:30');
  await dialog().getByRole('button', { name: 'Add to calendar' }).click();
  await flash('Added to the calendar');
  await expect(page.locator('.prop')).toHaveCount(0);
});

test('rules: add, move, edit, delete', async () => {
  await page.getByRole('link', { name: 'Rules and access' }).click();
  await page.getByRole('button', { name: 'Add rule' }).click();
  await dialog().locator('select[name=kind]').selectOption('organizer_domain');
  await dialog().locator('input[name=pattern]').fill('acme.example');
  await dialog().locator('input[name=category]').fill('Acme');
  await dialog().locator('button[type=submit]').click();
  await flash('Rules updated');
  const rows = page.locator('table').first().locator('tbody tr');
  await expect(rows.nth(2)).toContainText('acme.example');
  const menu = async (n) => page.getByRole('button', { name: `Actions for rule ${n}` }).click();
  await menu(3);
  await dialog().getByRole('button', { name: /up/i }).click();
  await expect(rows.nth(1)).toContainText('acme.example');
  await menu(2);
  await dialog().getByRole('button', { name: /down/i }).click();
  await expect(rows.nth(2)).toContainText('acme.example');
  await menu(3);
  await dialog().getByRole('button', { name: 'Edit' }).click();
  await dialog().locator('input[name=category]').fill('Acme Inc');
  await dialog().locator('button[type=submit]').click();
  await expect(rows.nth(2)).toContainText('Acme Inc');
  await menu(3);
  await dialog().getByRole('button', { name: /Delete/ }).click();
  await expect(rows).toHaveCount(3);
  await menu(3);
  await expect(dialog().getByRole('button', { name: 'Edit' })).toBeVisible();
  await expect(dialog().getByRole('button', { name: /Delete/ })).toHaveCount(0);
  await page.keyboard.press('Escape');
  await expect(dialog()).toBeHidden();
});

test('tokens: create once, revoke', async () => {
  await page.getByRole('button', { name: 'New token' }).click();
  await dialog().locator('input[name=agent]').fill('inbox');
  await dialog().getByText('Look up events').click();
  await dialog().locator('button[type=submit]').click();
  await expect(dialog().getByText(/^cm_/)).toBeVisible();
  const token = (await dialog().getByText(/^cm_/).textContent()).trim();
  const call = () => page.request.get('/api/v1/health', { headers: { authorization: `Bearer ${token}` } });
  expect((await call()).status()).toBe(200);
  await page.goto('/rules');
  await expect(page.getByText(`cm_…${token.slice(-4)}`)).toBeVisible();
  expect(await page.content()).not.toContain(token);
  await page.getByRole('button', { name: 'Actions for inbox' }).click();
  await dialog().getByRole('button', { name: /Revoke/ }).click();
  await flash('Token revoked');
  expect((await call()).status()).toBe(401);
});

test('settings are saved', async () => {
  await page.getByLabel('Hold title').fill('BUSY');
  await page.getByLabel('Mirror ahead').selectOption('6');
  await page.getByText('Unanswered invitations block time').click();
  await expect(page.locator('input[name=all_day_block]')).not.toBeChecked();
  await page.getByLabel('Send through').fill('nonsense');
  await page.getByRole('button', { name: 'Save changes' }).click();
  await flash('host:port');
  await page.getByLabel('Hold title').fill('BUSY');
  await page.getByLabel('Source fails for').fill('4 polls');
  await page.getByRole('button', { name: 'Save changes' }).click();
  await flash('Saved');
  await page.reload();
  await expect(page.getByLabel('Hold title')).toHaveValue('BUSY');
  await expect(page.getByLabel('Source fails for')).toHaveValue('4 polls');
  await page.goto('/');
  await expect(page.getByText('BUSY holds on Google')).toBeVisible();
});

test('narrow screens do not overflow, and sign out works', async () => {
  await page.setViewportSize({ width: 390, height: 800 });
  for (const u of ['/', '/sources', '/sources?new=1&type=google', '/invitations', '/rules']) {
    await page.goto(u);
    expect(await page.evaluate(() => document.documentElement.scrollWidth), u).toBeLessThanOrEqual(390);
  }
  await page.getByRole('button', { name: 'Sign out' }).click();
  await expect(page).toHaveURL(/signin/);
  await page.goto('/rules');
  await expect(page).toHaveURL(/signin/);
});
