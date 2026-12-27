// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { goto } from '$app/navigation';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import type { Show } from '#lib/shows.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import ShowPage from './+page.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('$app/state', () => ({
	page: { params: { id: '7' }, url: new URL('http://localhost/shows/7') }
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), PATCH: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const del = vi.mocked(api.DELETE);

const show: Show = {
	id: 7,
	tmdbId: 1,
	tvdbId: 2,
	title: 'Pilot Show',
	sortTitle: 'pilot show',
	year: 2026,
	monitored: true,
	monitorNewItems: 'all',
	seasonFolder: true,
	status: 'continuing',
	seriesType: 'standard',
	network: 'Network',
	runtime: 45,
	overview: 'Overview',
	posterPath: null,
	originalTitle: null,
	folderName: 'Pilot Show',
	aliases: [],
	tags: [],
	rootFolderId: 1,
	addedAt: '2026-01-01T00:00:00.000Z',
	updatedAt: '2026-01-01T00:00:00.000Z',
	profiles: [
		{ id: 9, qualityProfileId: 10, isPrimary: false },
		{ id: 8, qualityProfileId: 11, isPrimary: true }
	],
	seasons: []
};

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
		permissions: ['library:read', 'library:delete', 'profiles:read'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('ShowPage', () => {
	it('asks for confirmation before removing a quality profile', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/shows/{id}') {
				return { data: show, error: undefined, response: { status: 200 } };
			}
			if (path === '/api/v1/quality-profiles') {
				return {
					data: [
						{ id: 10, name: 'Movies HD', mediaKind: 'movie' },
						{ id: 11, name: 'TV HD', mediaKind: 'show' }
					],
					error: undefined
				};
			}
			if (path === '/api/v1/tags') return { data: [], error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		del.mockResolvedValue({ data: undefined, error: undefined } as never);

		render(ShowPage, {}, { wrapper: QueryWrapper });
		const row = (await screen.findByText('Movies HD')).closest('tr');
		if (!row) throw new Error('The profile row did not render.');

		await fireEvent.click(within(row).getByRole('button', { name: 'Remove' }));
		expect(del).not.toHaveBeenCalled();
		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Remove Movies HD from this show?')).toBeTruthy();
		expect(
			within(dialog).getByText(/Its episode files stay in the library as unmanaged files\./)
		).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		expect(del).not.toHaveBeenCalled();

		await fireEvent.click(within(row).getByRole('button', { name: 'Remove' }));
		const confirming = await screen.findByRole('alertdialog');
		await fireEvent.click(within(confirming).getByRole('button', { name: 'Remove' }));
		await vi.waitFor(() =>
			expect(del).toHaveBeenCalledWith('/api/v1/shows/{id}/profiles/{pid}', {
				params: { path: { id: 7, pid: 9 } }
			})
		);
	});

	function answerGets() {
		get.mockImplementation((async (path: string) =>
			path === '/api/v1/shows/{id}'
				? { data: show, error: undefined, response: { status: 200 } }
				: { data: [], error: undefined }) as never);
	}

	async function openDelete() {
		answerGets();
		render(ShowPage, {}, { wrapper: QueryWrapper });
		await fireEvent.click(await screen.findByRole('button', { name: 'Delete' }));
		return screen.findByRole('alertdialog');
	}

	it.each([false, true])('deletes the show with deleteFiles=%s', async (deleteFiles) => {
		del.mockResolvedValue({ data: undefined, error: undefined } as never);
		const dialog = await openDelete();
		expect(del).not.toHaveBeenCalled();
		if (deleteFiles) await fireEvent.click(within(dialog).getByRole('checkbox'));
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() => expect(goto).toHaveBeenCalledWith('/shows'));
		expect(del).toHaveBeenCalledExactlyOnceWith('/api/v1/shows/{id}', {
			params: { path: { id: 7 }, query: { deleteFiles } }
		});
	});

	it('keeps the dialog open when the delete is refused', async () => {
		del.mockResolvedValue({
			data: undefined,
			error: { title: 'Conflict', detail: 'The show has active downloads.' }
		} as never);
		const dialog = await openDelete();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		expect(await within(dialog).findByText('The show has active downloads.')).toBeTruthy();
		expect(goto).not.toHaveBeenCalled();
	});

	it('hides Delete without library:delete', async () => {
		answerGets();
		if (session.me) session.me.permissions = ['library:read'];
		render(ShowPage, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: /Pilot Show/ });
		expect(screen.queryByRole('button', { name: 'Delete' })).toBeNull();
	});
});
