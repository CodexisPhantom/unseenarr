// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import ApiKeyFormDialog from '#lib/components/api-key-form-dialog.svelte';
import { session, type Permission } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn() }
}));

const post = vi.mocked(api.POST);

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
			name: 'Owner',
			email: 'owner@example.com',
			twoFactorEnabled: false,
			twoFactorRequired: false
		},
		roles: [],
		isOwner: true,
		permissions: [
			'library:read',
			'queue:read',
			'indexers:read',
			'clients:read',
			'profiles:read',
			'settings:read',
			'library:edit',
			'library:add',
			'library:delete',
			'search:run'
		],
		scopedPermissions: []
	};
});

async function renderDialog(catalog: Permission[]) {
	render(ApiKeyFormDialog, { props: { open: true, catalog } }, { wrapper: QueryWrapper });
	await screen.findByLabelText('Name');
	return document.querySelector('form')!;
}

describe('api-key-form-dialog presets', () => {
	it('fills the name and every preset permission the user holds', async () => {
		const catalog: Permission[] = [
			'library:read',
			'queue:read',
			'indexers:read',
			'clients:read',
			'profiles:read',
			'settings:read'
		];
		post.mockResolvedValue({ data: { key: 'secret', apiKey: {} } } as never);
		const form = await renderDialog(catalog);
		await fireEvent.click(screen.getByRole('button', { name: 'Read-only' }));
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/me/api-keys', {
				body: { name: 'Read-only', permissions: catalog }
			})
		);
	});

	it('leaves out preset permissions the user cannot grant', async () => {
		session.me = { ...session.me!, permissions: ['library:read', 'queue:read'] };
		post.mockResolvedValue({ data: { key: 'secret', apiKey: {} } } as never);
		const form = await renderDialog(['library:read', 'queue:read', 'library:add']);
		await fireEvent.click(screen.getByRole('button', { name: 'Seerr' }));
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/me/api-keys', {
				body: { name: 'Seerr', permissions: ['library:read', 'queue:read'] }
			})
		);
	});

	it('keeps a name the user typed when a preset is clicked', async () => {
		const catalog: Permission[] = [
			'library:read',
			'queue:read',
			'indexers:read',
			'clients:read',
			'profiles:read',
			'settings:read'
		];
		post.mockResolvedValue({ data: { key: 'secret', apiKey: {} } } as never);
		const form = await renderDialog(catalog);
		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'My key' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Read-only' }));
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/me/api-keys', {
				body: { name: 'My key', permissions: catalog }
			})
		);
	});

	it('shows each preset description as visible text', async () => {
		await renderDialog(['library:read', 'queue:read']);
		expect(
			screen.getByText(
				'Browse the library and see downloads, indexers, clients, profiles and settings.'
			)
		).toBeTruthy();
		expect(
			screen.getByText('Connect Seerr to the Radarr and Sonarr compatibility API.')
		).toBeTruthy();
	});
});
