// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { goto } from '$app/navigation';
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import SecuritySection from '#lib/components/security-section.svelte';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), PUT: vi.fn() }
}));
vi.mock('#lib/auth-client.js', () => ({
	authClient: {
		passkey: {
			listUserPasskeys: vi.fn().mockResolvedValue({ data: [], error: null }),
			addPasskey: vi.fn(),
			deletePasskey: vi.fn()
		},
		twoFactor: {
			enable: vi.fn(),
			disable: vi.fn(),
			verifyTotp: vi.fn()
		}
	}
}));

const put = vi.mocked(api.PUT);
const clear = vi.spyOn(QueryClient.prototype, 'clear');

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});
beforeEach(async () => {
	await setup();
	session.me = {
		user: {
			id: 'u1',
			name: 'Member',
			email: 'member@example.com',
			twoFactorEnabled: false,
			twoFactorRequired: false
		},
		roles: [],
		isOwner: false,
		permissions: [],
		scopedPermissions: []
	};
});

async function fillPasswords(current: string, next: string, confirm: string) {
	render(SecuritySection, {}, { wrapper: QueryWrapper });
	await fireEvent.input(screen.getByLabelText('Current password'), {
		target: { value: current }
	});
	await fireEvent.input(screen.getByLabelText('New password'), {
		target: { value: next }
	});
	await fireEvent.input(screen.getByLabelText('Confirm new password'), {
		target: { value: confirm }
	});
	const form = screen.getByRole('button', { name: 'Change password' }).closest('form');
	if (!form) throw new Error('The password form did not render.');
	await fireEvent.submit(form);
}

describe('SecuritySection password change', () => {
	it('sends the current and new password and signs out to the login page', async () => {
		put.mockResolvedValue({ data: undefined } as never);
		await fillPasswords('correct horse', 'another long one', 'another long one');

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/me/password', {
				body: { currentPassword: 'correct horse', newPassword: 'another long one' }
			})
		);
		await vi.waitFor(() =>
			expect(goto).toHaveBeenCalledWith('/login?passwordChanged=1', { invalidateAll: true })
		);
		expect(clear).toHaveBeenCalledTimes(1);
		expect(session.me).toBeNull();
	});

	it('refuses a confirmation that does not match without calling the API', async () => {
		await fillPasswords('correct horse', 'another long one', 'other long one');

		expect(await screen.findByText('The new passwords do not match.')).toBeTruthy();
		expect(put).not.toHaveBeenCalled();
	});

	it('shows the current password refusal from the server and stays signed in', async () => {
		put.mockResolvedValue({
			data: undefined,
			error: {
				type: 'https://unseenarr.invalid/problems/wrong_password',
				title: 'The current password is wrong',
				status: 403,
				code: 'wrong_password',
				errors: [
					{ field: 'currentPassword', message: 'The current password is wrong' }
				]
			}
		} as never);
		await fillPasswords('not the password', 'another long one', 'another long one');

		expect(await screen.findByText('The current password is wrong')).toBeTruthy();
		const current = screen.getByLabelText('Current password');
		await vi.waitFor(() => expect(current.getAttribute('aria-invalid')).toBe('true'));
		expect(current.getAttribute('aria-describedby')).toBeTruthy();
		expect(session.me).not.toBeNull();
		expect(goto).not.toHaveBeenCalled();
		expect(clear).not.toHaveBeenCalled();
	});

	it('links the new password rule to its input', () => {
		render(SecuritySection, {}, { wrapper: QueryWrapper });
		const input = screen.getByLabelText('New password');
		const hint = screen.getByText('10 to 128 characters.');
		expect(hint.id).toBe('new-password-hint');
		expect(input.getAttribute('aria-describedby')).toContain('new-password-hint');
		expect(input.getAttribute('minlength')).toBe('10');
		expect(input.getAttribute('maxlength')).toBe('128');
	});
});
