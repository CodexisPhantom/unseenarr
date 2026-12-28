// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import ServerAddressesPage from './+page.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), PUT: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);
const put = vi.mocked(api.PUT);
const del = vi.mocked(api.DELETE);

const hd = {
	id: 1,
	name: 'HD',
	mediaKind: 'movie',
	language: 'any',
	cutoff: 7,
	upgradeAllowed: true,
	minFormatScore: 0,
	cutoffFormatScore: 0,
	minUpgradeFormatScore: 1,
	items: [],
	protocolPreference: null,
	formatScores: []
};
const anime = { ...hd, id: 2, name: 'Anime HD' };
const uhd = { ...hd, id: 3, name: '4K' };

function address(id: number, mediaKind: string, slug: string, profiles: typeof hd[]) {
	return {
		id,
		mediaKind,
		slug,
		profiles: profiles.map((profile) => ({ id: profile.id, name: profile.name })),
		createdAt: '',
		updatedAt: ''
	};
}

const initialAddresses = [
	address(1, 'movie', 'hd', [hd, anime]),
	address(2, 'movie', '4k', [uhd])
];

function signIn(permissions: string[]) {
	session.me = {
		user: {
			id: 'u1',
			name: 'Owner',
			email: 'owner@example.com',
			twoFactorEnabled: false,
			twoFactorRequired: false
		},
		roles: [],
		isOwner: false,
		permissions: permissions as never,
		scopedPermissions: []
	};
}

function mockGet(addresses = initialAddresses) {
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/compat-addresses') return { data: addresses, error: undefined };
		if (path === '/api/v1/quality-profiles') return { data: [hd, anime, uhd], error: undefined };
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
}

beforeEach(async () => {
	await setup();
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('server addresses page', () => {
	it('requires settings:manage to show the page', async () => {
		signIn(['settings:read']);
		render(ServerAddressesPage, {}, { wrapper: QueryWrapper });
		expect(await screen.findByText(/settings:manage/)).toBeTruthy();
		expect(get).not.toHaveBeenCalled();
	});

	it('disables New and Edit without profiles:read and explains why', async () => {
		signIn(['settings:manage']);
		mockGet();
		render(ServerAddressesPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('/radarr/hd');
		const newButton = screen.getByRole('button', { name: 'New address' }) as HTMLButtonElement;
		expect(newButton.disabled).toBe(true);
		const row = screen.getByText('/radarr/hd').closest('tr')!;
		const edit = within(row).getByRole('button', { name: 'Edit' }) as HTMLButtonElement;
		expect(edit.disabled).toBe(true);
		expect(screen.getByText(/Creating or editing an address needs/).textContent).toContain(
			'profiles:read'
		);
	});

	it('lists addresses with profiles and copies the Seerr values', async () => {
		signIn(['settings:read', 'settings:manage', 'profiles:read']);
		mockGet();
		const writeText = vi.fn().mockResolvedValue(undefined);
		Object.assign(navigator, { clipboard: { writeText } });
		render(ServerAddressesPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('/radarr/hd')).toBeTruthy();
		expect(screen.getByText('HD, Anime HD')).toBeTruthy();
		expect(screen.getByText('/radarr/4k')).toBeTruthy();

		const row = screen.getByText('/radarr/hd').closest('tr')!;
		await fireEvent.click(within(row).getByRole('button', { name: 'Copy values for /radarr/hd' }));
		expect(writeText).toHaveBeenCalledWith(
			'URL base: /radarr/hd\nQuality profiles: HD, Anime HD'
		);
		expect(within(row).getByRole('button', { name: 'Copy values for /radarr/hd' }).textContent).toContain(
			'Copied'
		);
	});

	it('creates an address with ordered profiles', async () => {
		signIn(['settings:read', 'settings:manage', 'profiles:read']);
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/compat-addresses')
				return { data: [address(2, 'movie', '4k', [uhd])], error: undefined };
			if (path === '/api/v1/quality-profiles')
				return { data: [hd, anime, uhd], error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		post.mockResolvedValue({ data: initialAddresses[0], error: undefined } as never);
		render(ServerAddressesPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('/radarr/4k');

		await fireEvent.click(screen.getByRole('button', { name: 'New address' }));
		await fireEvent.input(screen.getByLabelText('URL slug'), { target: { value: 'hd' } });
		await vi.waitFor(() =>
			expect(
				(screen.getByRole('combobox', { name: 'Add profile' }) as HTMLButtonElement).disabled
			).toBe(false)
		);
		async function add(name: string) {
			const picker = screen.getByRole('combobox', { name: 'Add profile' });
			await fireEvent.pointerDown(picker, { button: 0, pointerType: 'mouse' });
			const option = await screen.findByRole('option', { name });
			await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
			await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		}
		await add('Anime HD');
		await add('HD');
		await fireEvent.click(screen.getByRole('button', { name: 'Move HD up' }));
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/compat-addresses', {
				body: { mediaKind: 'movie', slug: 'hd', profileIds: [hd.id, anime.id] }
			})
		);
	});

	it('edits an address and blocks an empty profile list', async () => {
		signIn(['settings:read', 'settings:manage', 'profiles:read']);
		mockGet();
		put.mockResolvedValue({ data: initialAddresses[0], error: undefined } as never);
		render(ServerAddressesPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('/radarr/hd');

		const row = screen.getByText('/radarr/hd').closest('tr')!;
		await fireEvent.click(within(row).getByRole('button', { name: 'Edit' }));
		await fireEvent.click(screen.getByRole('button', { name: 'Remove HD' }));
		await fireEvent.click(screen.getByRole('button', { name: 'Remove Anime HD' }));
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));
		expect(put).not.toHaveBeenCalled();
		expect(await screen.findByText('Choose at least one profile.')).toBeTruthy();
	});

	it('deletes an address after confirmation', async () => {
		signIn(['settings:read', 'settings:manage', 'profiles:read']);
		mockGet();
		del.mockResolvedValue({ data: undefined, error: undefined } as never);
		render(ServerAddressesPage, {}, { wrapper: QueryWrapper });
		await screen.findByText('/radarr/hd');

		const row = screen.getByText('/radarr/hd').closest('tr')!;
		await fireEvent.click(within(row).getByRole('button', { name: 'Delete' }));
		const dialog = await screen.findByRole('alertdialog');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() =>
			expect(del).toHaveBeenCalledWith('/api/v1/compat-addresses/{id}', {
				params: { path: { id: 1 } }
			})
		);
	});
});
