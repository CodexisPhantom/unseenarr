// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { goto } from '$app/navigation';
import { authClient } from '#lib/auth-client.js';
import UserMenuTestFixture from '#lib/components/user-menu-test-fixture.svelte';
import { events } from '#lib/events.svelte.js';
import { session } from '#lib/session.svelte.js';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('#lib/auth-client.js', () => ({
	authClient: { signOut: vi.fn() }
}));

const signOut = vi.mocked(authClient.signOut);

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

const originalEventSource = globalThis.EventSource;

afterEach(() => {
	cleanup();
	events.disconnect();
	globalThis.EventSource = originalEventSource;
	session.me = null;
	vi.clearAllMocks();
});

beforeEach(async () => {
	await setup();
	MockEventSource.instances = [];
	globalThis.EventSource = MockEventSource as unknown as typeof EventSource;
	signOut.mockResolvedValue({ data: { success: true }, error: null } as never);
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

async function openMenuAndClickSignOut() {
	const trigger = screen.getByRole('button');
	await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
	const signOutItem = await screen.findByRole('menuitem', { name: /sign out/i });
	await fireEvent.click(signOutItem);
}

describe('UserMenu', () => {
	it('clears seeded queries before goto and disconnects events when signing out', async () => {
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

		render(UserMenuTestFixture, { props: { client } });
		await openMenuAndClickSignOut();

		await vi.waitFor(() => expect(goto).toHaveBeenCalledWith('/login', { invalidateAll: true }));
		expect(signOut).toHaveBeenCalledTimes(1);
		expect(cachedAtGoto).toBeUndefined();
		expect(sourceClosedAtGoto).toBe(true);
		expect(client.getQueryData(['movies'])).toBeUndefined();
		expect(client.getQueryCache().getAll()).toHaveLength(0);
		expect(events.connected).toBe(false);
		expect(session.me).toBeNull();
		expect(screen.queryByRole('alert')).toBeNull();
	});

	it('shows an alert and keeps events connected when sign-out returns an error', async () => {
		const client = new QueryClient();
		client.setQueryData(['movies'], [{ id: 1 }]);
		events.connect(client);
		const source = MockEventSource.instances[0]!;
		source.emitOpen();
		signOut.mockResolvedValue({
			data: null,
			error: { message: 'The server is unavailable.', status: 500 }
		} as never);

		render(UserMenuTestFixture, { props: { client } });
		await openMenuAndClickSignOut();

		await vi.waitFor(() => expect(signOut).toHaveBeenCalledTimes(1));
		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('The server is unavailable.');
		expect(source.closed).toBe(false);
		expect(events.connected).toBe(true);
		expect(client.getQueryData(['movies'])).toEqual([{ id: 1 }]);
		expect(session.me).not.toBeNull();
		expect(goto).not.toHaveBeenCalled();
	});

	it('shows an alert and keeps events connected when sign-out rejects', async () => {
		const client = new QueryClient();
		client.setQueryData(['movies'], [{ id: 1 }]);
		events.connect(client);
		const source = MockEventSource.instances[0]!;
		source.emitOpen();
		signOut.mockRejectedValue(new Error('Offline'));

		render(UserMenuTestFixture, { props: { client } });
		await openMenuAndClickSignOut();

		await vi.waitFor(() => expect(signOut).toHaveBeenCalledTimes(1));
		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toBe('Sign out failed. Check your connection and try again.');
		expect(source.closed).toBe(false);
		expect(events.connected).toBe(true);
		expect(client.getQueryData(['movies'])).toEqual([{ id: 1 }]);
		expect(session.me).not.toBeNull();
		expect(goto).not.toHaveBeenCalled();
	});
});
