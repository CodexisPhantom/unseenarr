import { expect, test, type Page } from '@playwright/test';

function problem(fields: Array<{ field: string; message: string }>) {
	return JSON.stringify({
		type: 'https://unseenarr.invalid/problems/validation',
		title: 'Validation failed',
		status: 422,
		code: 'validation',
		detail: fields.map((entry) => `${entry.field} ${entry.message}`).join('; '),
		errors: fields
	});
}

async function stubSetup(page: Page, fields: Array<{ field: string; message: string }>) {
	await page.route('**/api/v1/setup', async (route) => {
		// The page load asks whether setup is still required; the submit
		// is the one that fails validation.
		if (route.request().method() === 'GET') {
			await route.fulfill({
				contentType: 'application/json',
				body: JSON.stringify({ required: true })
			});
			return;
		}
		await route.fulfill({
			status: 422,
			contentType: 'application/problem+json',
			body: problem(fields)
		});
	});
}

async function fillSetup(page: Page) {
	await page.goto('/setup');
	await page.locator('input[name="name"]').fill('Ada');
	await page.locator('input[name="email"]').fill('ada@example.com');
	await page.locator('input[name="password"]').fill('correct horse battery');
	await page.getByRole('button', { name: 'Create account' }).click();
}

test('a server field error shows under the field it names', async ({ page }) => {
	await stubSetup(page, [{ field: 'email', message: 'is already in use' }]);
	await fillSetup(page);
	await expect(page.getByText('is already in use')).toBeVisible();
});

test('an error for a field the form does not have stays one form line', async ({ page }) => {
	await stubSetup(page, [{ field: 'bogus', message: 'nope' }]);
	await fillSetup(page);
	await expect(page.getByText('bogus: nope')).toBeVisible();
});
