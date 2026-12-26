// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { goto } from '$app/navigation';
import { cleanup, fireEvent, render, screen, setup, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { authClient } from '#lib/auth-client.js';
import SecuritySectionTestFixture from '#lib/components/security-section-test-fixture.svelte';
import { events } from '#lib/events.svelte.js';
import { session } from '#lib/session.svelte.js';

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

type Listener = (event: MessageEvent<string>) => void;

class MockEventSource {
	static instances: MockEventSource[] = [];

	readonly url: string;
	onopen: ((event: Event) => void) | null = null;
	onerror: ((event: Event) => void) | null = null;
	closed = false;
	private listeners = new Map<string, Set<Listener>>();

	constructor(url: string) {
		this.url = url;
		MockEventSource.instances.push(this);
	}

	addEventListener(type: string, listener: Listener): void {
		let bucket = this.listeners.get(type);
		if (!bucket) {
			bucket = new Set();
			this.listeners.set(type, bucket);
		}
		bucket.add(listener);
	}

	close(): void {
		this.closed = true;
	}

	emitOpen(): void {
		this.onopen?.(new Event('open'));
	}
}

const put = vi.mocked(api.PUT);
const originalEventSource = globalThis.EventSource;

afterEach(() => {
	cleanup();
	events.disconnect();
	globalThis.EventSource = originalEventSource;
	vi.mocked(goto).mockReset();
	session.me = null;
	vi.clearAllMocks();
});
beforeEach(async () => {
	await setup();
	MockEventSource.instances = [];
	globalThis.EventSource = MockEventSource as unknown as typeof EventSource;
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

async function fillPasswords(
	current: string,
	next: string,
	confirm: string,
	client = new QueryClient()
) {
	render(SecuritySectionTestFixture, { props: { client } });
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
	it('sends the password, clears seeded queries before goto and disconnects events', async () => {
		put.mockResolvedValue({ data: undefined } as never);
		const client = new QueryClient();
		client.setQueryData(['movies'], [{ id: 1 }]);
		events.connect(client);
		const source = MockEventSource.instances[0]!;
		source.emitOpen();
		expect(events.connected).toBe(true);

		let cachedAtGoto: unknown = 'goto not called';
		let sourceClosedAtGoto: boolean | undefined;
		vi.mocked(goto).mockImplementation(async () => {
			cachedAtGoto = client.getQueryData(['movies']);
			sourceClosedAtGoto = source.closed;
		});

		await fillPasswords('correct horse', 'another long one', 'another long one', client);

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/me/password', {
				body: { currentPassword: 'correct horse', newPassword: 'another long one' }
			})
		);
		await vi.waitFor(() =>
			expect(goto).toHaveBeenCalledWith('/login?passwordChanged=1', { invalidateAll: true })
		);
		expect(cachedAtGoto).toBeUndefined();
		expect(sourceClosedAtGoto).toBe(true);
		expect(client.getQueryData(['movies'])).toBeUndefined();
		expect(events.connected).toBe(false);
		expect(session.me).toBeNull();
	});

	it('refuses a confirmation that does not match without calling the API', async () => {
		await fillPasswords('correct horse', 'another long one', 'other long one');

		expect(await screen.findByText('The new passwords do not match.')).toBeTruthy();
		expect(put).not.toHaveBeenCalled();
	});

	it('shows the current password refusal from the server and stays signed in', async () => {
		const client = new QueryClient();
		client.setQueryData(['movies'], [{ id: 1 }]);
		events.connect(client);
		const source = MockEventSource.instances[0]!;
		source.emitOpen();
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
		await fillPasswords('not the password', 'another long one', 'another long one', client);

		expect(await screen.findByText('The current password is wrong')).toBeTruthy();
		const current = screen.getByLabelText('Current password');
		await vi.waitFor(() => expect(current.getAttribute('aria-invalid')).toBe('true'));
		expect(current.getAttribute('aria-describedby')).toBeTruthy();
		expect(session.me).not.toBeNull();
		expect(goto).not.toHaveBeenCalled();
		expect(client.getQueryData(['movies'])).toEqual([{ id: 1 }]);
		expect(events.connected).toBe(true);
		expect(source.closed).toBe(false);
	});

	it('links the new password rule to its input', () => {
		render(SecuritySectionTestFixture, { props: { client: new QueryClient() } });
		const input = screen.getByLabelText('New password');
		const hint = screen.getByText('10 to 128 characters.');
		expect(hint.id).toBe('new-password-hint');
		expect(input.getAttribute('aria-describedby')).toContain('new-password-hint');
		expect(input.getAttribute('minlength')).toBe('10');
		expect(input.getAttribute('maxlength')).toBe('128');
	});
});

describe('SecuritySection policy and passkeys', () => {
	it('shows the selected two-factor policy label before the select opens', async () => {
		session.me = {
			user: {
				id: 'u1',
				name: 'Owner',
				email: 'owner@example.com',
				twoFactorEnabled: false,
				twoFactorRequired: false
			},
			roles: [],
			isOwner: true,
			permissions: ['settings:read', 'settings:manage'],
			scopedPermissions: []
		};
		vi.mocked(api.GET).mockResolvedValueOnce({
			data: { requireTwoFactor: 'owners', sessionDays: 30, overridden: [] },
			error: undefined
		} as never);
		render(SecuritySectionTestFixture, { props: { client: new QueryClient() } });

		const select = await screen.findByRole('combobox', {
			name: 'Required two-factor authentication'
		});
		expect(select.textContent?.trim()).toBe('Owners');
		expect(select.textContent).not.toContain('owners');
	});

	it('asks for confirmation before removing a passkey', async () => {
		vi.mocked(authClient.passkey.listUserPasskeys).mockResolvedValueOnce({
			data: [{ id: 'pk-1', name: 'Laptop' }],
			error: null
		} as never);
		vi.mocked(authClient.passkey.deletePasskey).mockResolvedValue({
			data: undefined,
			error: null
		} as never);
		render(SecuritySectionTestFixture, { props: { client: new QueryClient() } });
		const row = (await screen.findByText('Laptop')).closest('li');
		if (!row) throw new Error('The passkey row did not render.');

		await fireEvent.click(within(row).getByRole('button', { name: 'Remove' }));
		expect(authClient.passkey.deletePasskey).not.toHaveBeenCalled();
		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Remove this passkey?')).toBeTruthy();
		expect(
			within(dialog).getByText(/you must set up a second factor again to use the app\./)
		).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		expect(authClient.passkey.deletePasskey).not.toHaveBeenCalled();

		await fireEvent.click(within(row).getByRole('button', { name: 'Remove' }));
		const confirming = await screen.findByRole('alertdialog');
		await fireEvent.click(within(confirming).getByRole('button', { name: 'Remove' }));
		await vi.waitFor(() =>
			expect(authClient.passkey.deletePasskey).toHaveBeenCalledWith({ id: 'pk-1' })
		);
	});
});
