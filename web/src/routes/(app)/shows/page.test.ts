// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import ShowsPage from './+page.svelte';

vi.mock('$app/paths', () => ({
	resolve: (path: string, params?: Record<string, string>) => {
		let resolved = (path.startsWith('/') ? path : `/${path}`).replace('/(app)', '');
		for (const [key, value] of Object.entries(params ?? {})) {
			resolved = resolved.replace(`[${key}]`, value);
		}
		return resolved;
	}
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), PATCH: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

const show = {
	id: 7,
	title: 'Example Show',
	sortTitle: 'example show',
	originalTitle: null,
	year: 2020,
	monitored: true,
	posterPath: null,
	profiles: [],
	tags: [],
	seasons: []
};

const secondShow = {
	...show,
	id: 8,
	title: 'Second Show',
	sortTitle: 'second show'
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
		permissions: ['library:read', 'library:delete'],
		scopedPermissions: []
	};
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/shows') {
			return { data: [show], error: undefined, response: { status: 200 } };
		}
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
	post.mockResolvedValue({
		data: { deleted: [{ id: 7, title: 'Example Show' }], refused: [] },
		error: undefined,
		response: { status: 200 }
	} as never);
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('Shows bulk delete', () => {
	it('deletes the selected show from the selection bar with its files', async () => {
		render(ShowsPage, {}, { wrapper: QueryWrapper });
		expect((await screen.findAllByText('Example Show')).length).toBeGreaterThan(0);

		await fireEvent.click(screen.getByRole('button', { name: 'Bulk edit' }));
		expect(screen.queryByRole('button', { name: 'Edit selected' })).toBeNull();
		await fireEvent.click(screen.getByLabelText('Select Example Show'));
		await fireEvent.click(screen.getByRole('button', { name: 'Delete selected' }));

		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Delete 1 show?')).toBeTruthy();
		expect(
			within(dialog).getByText(/The show folder and its files stay on disk/)
		).toBeTruthy();
		await fireEvent.click(within(dialog).getAllByRole('checkbox')[0]);
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));

		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/shows/bulk-delete', {
				body: { ids: [7], deleteFiles: true, addImportExclusion: false }
			})
		);
		expect(await screen.findByText('Deleted 1 show: Example Show.')).toBeTruthy();
		expect(screen.queryByRole('button', { name: 'Delete selected' })).toBeNull();
	});

	it('reports refused shows while deleting the rest and keeps them selected', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/shows') {
				return { data: [show, secondShow], error: undefined, response: { status: 200 } };
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		post.mockResolvedValue({
			data: {
				deleted: [{ id: 7, title: 'Example Show' }],
				refused: [
					{
						id: 8,
						title: 'Second Show',
						code: 'active_downloads',
						message: 'The show has active downloads.'
					}
				]
			},
			error: undefined,
			response: { status: 200 }
		} as never);
		render(ShowsPage, {}, { wrapper: QueryWrapper });
		expect((await screen.findAllByText('Example Show')).length).toBeGreaterThan(0);

		await fireEvent.click(screen.getByRole('button', { name: 'Bulk edit' }));
		await fireEvent.click(screen.getByLabelText('Select Example Show'));
		await fireEvent.click(screen.getByLabelText('Select Second Show'));
		await fireEvent.click(screen.getByRole('button', { name: 'Delete selected' }));
		const dialog = await screen.findByRole('alertdialog');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));

		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/shows/bulk-delete', {
				body: { ids: [7, 8], deleteFiles: false, addImportExclusion: false }
			})
		);
		expect(
			await screen.findByText(
				'Deleted 1 show: Example Show. Not deleted 1 show. Second Show: The show has active downloads.'
			)
		).toBeTruthy();
		expect(screen.getByText('1 selected')).toBeTruthy();
		expect(
			screen.getByLabelText('Select Second Show').getAttribute('aria-checked')
		).toBe('true');
	});

	it('hides selection without library:edit or library:delete', async () => {
		session.me = { ...session.me!, permissions: ['library:read'] };
		render(ShowsPage, {}, { wrapper: QueryWrapper });
		expect((await screen.findAllByText('Example Show')).length).toBeGreaterThan(0);
		expect(screen.queryByRole('button', { name: 'Bulk edit' })).toBeNull();
	});
});
