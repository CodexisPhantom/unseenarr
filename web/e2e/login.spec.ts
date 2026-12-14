import { expect, test } from '@playwright/test';

test('sign-in validates the email and password in the form', async ({ page }) => {
	// The login page load asks whether setup is still needed and whether a
	// session already exists; answer both so no real API has to run.
	await page.route('**/api/v1/setup', (route) =>
		route.fulfill({ contentType: 'application/json', body: JSON.stringify({ required: false }) })
	);
	await page.route('**/api/v1/me', (route) =>
		route.fulfill({
			status: 401,
			contentType: 'application/problem+json',
			body: JSON.stringify({
				type: 'https://unseenarr.invalid/problems/unauthorized',
				title: 'Sign in required',
				status: 401,
				code: 'unauthorized',
				detail: 'Sign in required.',
				errors: []
			})
		})
	);
	await page.goto('/login');
	// Card.Title renders a div, not a heading element.
	await expect(page.getByText('Sign in to Unseenarr')).toBeVisible();

	await page.getByRole('button', { name: 'Sign in', exact: true }).click();
	await expect(page.getByText('Enter a valid email address')).toBeVisible();
	await expect(page.getByText('Enter your password')).toBeVisible();

	await page.locator('input[name="email"]').fill('not-an-email');
	await page.locator('input[name="password"]').fill('a password');
	await page.getByRole('button', { name: 'Sign in', exact: true }).click();

	// The email error stays; the filled password has none.
	await expect(page.getByText('Enter a valid email address')).toBeVisible();
	await expect(page.getByText('Enter your password')).toHaveCount(0);
});
