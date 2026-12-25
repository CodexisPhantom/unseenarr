// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { goto } from '$app/navigation';
import { authClient } from '#lib/auth-client.js';
import UserMenuTestFixture from '#lib/components/user-menu-test-fixture.svelte';
import { session } from '#lib/session.svelte.js';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('#lib/auth-client.js', () => ({
	authClient: { signOut: vi.fn() }
}));

const signOut = vi.mocked(authClient.signOut);

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

beforeEach(async () => {
	await setup();
	signOut.mockResolvedValue({} as never);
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

describe('UserMenu', () => {
	it('clears cached queries when signing out', async () => {
		const client = new QueryClient();
		client.setQueryData(['movies'], [{ id: 1 }]);
		render(UserMenuTestFixture, { props: { client } });

		const trigger = screen.getByRole('button');
		await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
		const signOutItem = await screen.findByRole('menuitem', { name: /sign out/i });
		await fireEvent.click(signOutItem);

		await vi.waitFor(() => expect(goto).toHaveBeenCalledWith('/login', { invalidateAll: true }));
		expect(signOut).toHaveBeenCalledTimes(1);
		expect(client.getQueryData(['movies'])).toBeUndefined();
		expect(client.getQueryCache().getAll()).toHaveLength(0);
		expect(session.me).toBeNull();
	});
});
