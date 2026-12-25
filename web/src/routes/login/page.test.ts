// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vite-plus/test';
import { goto } from '$app/navigation';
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
	document.head.querySelector('meta[name="unseenarr-base"]')?.remove();
	page.url = new URL('http://localhost/login?passwordChanged=1');
	vi.clearAllMocks();
});

function setBase(value: string) {
	document.head.querySelector('meta[name="unseenarr-base"]')?.remove();
	if (!value) return;
	const meta = document.createElement('meta');
	meta.setAttribute('name', 'unseenarr-base');
	meta.setAttribute('content', value);
	document.head.append(meta);
}

async function signIn() {
	vi.mocked(authClient.signIn.email).mockResolvedValue({ data: null, error: null } as never);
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
}

describe('LoginPage redirect after sign-in', () => {
	it('adds the base path once when redirectTo is set', async () => {
		setBase('/unseenarr');
		page.url = new URL('http://localhost/unseenarr/login?redirectTo=%2Flibrary%3Fsort%3Dtitle');
		await signIn();
		await vi.waitFor(() =>
			expect(goto).toHaveBeenCalledWith('/unseenarr/library?sort=title', { invalidateAll: true })
		);
	});

	it('lands on the app root under a base path without redirectTo', async () => {
		setBase('/unseenarr');
		page.url = new URL('http://localhost/unseenarr/login');
		await signIn();
		await vi.waitFor(() =>
			expect(goto).toHaveBeenCalledWith('/unseenarr/', { invalidateAll: true })
		);
	});

	it('keeps the root install unchanged', async () => {
		page.url = new URL('http://localhost/login?redirectTo=%2Flibrary');
		await signIn();
		await vi.waitFor(() =>
			expect(goto).toHaveBeenCalledWith('/library', { invalidateAll: true })
		);
	});

	it('falls back to the base root for a foreign redirect target', async () => {
		setBase('/unseenarr');
		page.url = new URL('http://localhost/unseenarr/login?redirectTo=%2F%2Fevil.example');
		await signIn();
		await vi.waitFor(() =>
			expect(goto).toHaveBeenCalledWith('/unseenarr/', { invalidateAll: true })
		);
	});

	it('strips a base that an old bookmark already carries', async () => {
		setBase('/unseenarr');
		page.url = new URL(
			'http://localhost/unseenarr/login?redirectTo=%2Funseenarr%2Flibrary%3Fsort%3Dtitle'
		);
		await signIn();
		await vi.waitFor(() =>
			expect(goto).toHaveBeenCalledWith('/unseenarr/library?sort=title', { invalidateAll: true })
		);
	});

	it('rejects login and setup targets that carry the base', async () => {
		setBase('/unseenarr');
		for (const target of [
			'%2Funseenarr%2Flogin',
			'%2Funseenarr%2Flogin%2F',
			'%2Funseenarr%2Fsetup'
		]) {
			vi.mocked(goto).mockClear();
			page.url = new URL(`http://localhost/unseenarr/login?redirectTo=${target}`);
			await signIn();
			await vi.waitFor(() =>
				expect(goto).toHaveBeenCalledWith('/unseenarr/', { invalidateAll: true })
			);
			cleanup();
		}
	});

	it('keeps an app route whose name equals the base', async () => {
		setBase('/library');
		page.url = new URL('http://localhost/library/login?redirectTo=%2Flibrary');
		await signIn();
		await vi.waitFor(() =>
			expect(goto).toHaveBeenCalledWith('/library/library', { invalidateAll: true })
		);
	});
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
