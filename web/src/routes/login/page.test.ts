// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vite-plus/test';
import { authClient } from '#lib/auth-client.js';
import LoginPage from './+page.svelte';

const page = vi.hoisted(() => ({
	url: new URL('http://localhost/login?passwordChanged=1')
}));

vi.mock('$app/state', () => ({ page, navigating: null }));
vi.mock('$app/navigation', () => ({
	goto: vi.fn(),
	invalidateAll: vi.fn(),
	invalidate: vi.fn(),
	beforeNavigate: vi.fn(),
	afterNavigate: vi.fn()
}));
vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`),
	asset: (path: string) => `/${path}`
}));
vi.mock('$app/forms', async (importOriginal) => ({
	...(await importOriginal<typeof import('$app/forms')>()),
	applyAction: vi.fn()
}));
vi.mock('#lib/auth-client.js', () => ({
	authClient: {
		signIn: {
			email: vi.fn(),
			passkey: vi.fn()
		},
		twoFactor: {
			verifyTotp: vi.fn(),
			verifyBackupCode: vi.fn()
		}
	}
}));

afterEach(() => {
	cleanup();
	vi.clearAllMocks();
});

describe('LoginPage password changed notice', () => {
	it('shows the notice above the password form', () => {
		render(LoginPage);
		expect(screen.getByRole('status').textContent).toContain(
			'Password changed. Sign in with your new password.'
		);
	});

	it('hides the notice once the two-factor challenge is shown', async () => {
		vi.mocked(authClient.signIn.email).mockResolvedValue({
			data: { twoFactorRedirect: true },
			error: null
		} as never);
		render(LoginPage);
		await fireEvent.input(screen.getByLabelText('Email'), {
			target: { value: 'member@example.com' }
		});
		await fireEvent.input(screen.getByLabelText('Password'), {
			target: { value: 'correct horse' }
		});
		const form = screen.getByRole('button', { name: 'Sign in' }).closest('form');
		if (!form) throw new Error('The sign-in form did not render.');
		await fireEvent.submit(form);

		expect(await screen.findByLabelText('Authenticator code')).toBeTruthy();
		expect(screen.queryByText('Password changed. Sign in with your new password.')).toBeNull();
	});
});
