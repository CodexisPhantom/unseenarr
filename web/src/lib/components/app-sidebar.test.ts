// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { navEntries } from '#lib/nav.js';
import { session } from '#lib/session.svelte.js';
import AppSidebarTestFixture from '#lib/components/app-sidebar-test-fixture.svelte';

vi.mock('$app/navigation', () => ({ afterNavigate: vi.fn() }));
vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`),
	asset: (path: string) => `/${path}`
}));
vi.mock('$app/state', () => ({
	page: { url: new URL('http://localhost/') }
}));
vi.mock('#lib/auth-client.js', () => ({
	authClient: { signOut: vi.fn() }
}));

beforeEach(async () => {
	await setup();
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
		permissions: [...new Set(navEntries.flatMap((entry) => entry.anyOf))],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('AppSidebar', () => {
	it('renders an icon and a link for every navigation entry', () => {
		render(AppSidebarTestFixture, { props: { client: new QueryClient() } });

		for (const entry of navEntries) {
			const link = screen.getByRole('link', { name: entry.title });
			expect(link.getAttribute('href')).toBe(`/${entry.path}`);
			expect(link.querySelector('svg')).not.toBeNull();
		}
	});
});
