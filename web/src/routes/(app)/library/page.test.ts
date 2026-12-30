// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, waitFor, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import LibraryPage from './+page.svelte';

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

const movies = [
	{
		id: 1,
		title: 'Alpha',
		sortTitle: 'alpha',
		originalTitle: null,
		year: 2020,
		monitored: true,
		posterPath: null,
		profiles: [],
		tags: [],
		folderName: 'Alpha (2020)'
	},
	{
		id: 2,
		title: 'Beta',
		sortTitle: 'beta',
		originalTitle: null,
		year: 2021,
		monitored: true,
		posterPath: null,
		profiles: [],
		tags: [],
		folderName: 'Beta (2021)'
	}
];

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
		if (path === '/api/v1/movies') {
			return { data: movies, error: undefined, response: { status: 200 } };
		}
		if (path === '/api/v1/tags') {
			return { data: [], error: undefined, response: { status: 200 } };
		}
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
	post.mockResolvedValue({
		data: {
			deleted: [{ id: 1, title: 'Alpha' }],
			refused: [
				{
					id: 2,
					title: 'Beta',
					code: 'active_downloads',
					message: 'The movie has active downloads.'
				}
			]
		},
		error: undefined,
		response: { status: 200 }
	} as never);
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('Library bulk delete', () => {
	it('deletes selected movies from the selection bar and lists deleted and refused titles', async () => {
		render(LibraryPage, {}, { wrapper: QueryWrapper });
		expect((await screen.findAllByText('Alpha')).length).toBeGreaterThan(0);

		await fireEvent.click(screen.getByRole('button', { name: 'Bulk edit' }));
		expect(screen.queryByRole('button', { name: 'Edit selected' })).toBeNull();
		await fireEvent.click(screen.getByLabelText('Select all filtered'));
		await fireEvent.click(screen.getByRole('button', { name: 'Delete selected' }));

		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Delete 2 movies?')).toBeTruthy();
		expect(
			within(dialog).getByText(/The movie folders and their files stay on disk/)
		).toBeTruthy();
		await fireEvent.click(within(dialog).getAllByRole('checkbox')[0]);
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));

		await waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/movies/bulk-delete', {
				body: { ids: [1, 2], deleteFiles: true, addImportExclusion: false }
			})
		);
		expect(
			await screen.findByText(
				'Deleted 1 movie: Alpha. Not deleted 1 movie. Beta: The movie has active downloads.'
			)
		).toBeTruthy();
		expect(screen.getByText('1 selected')).toBeTruthy();
		expect(
			screen.getByLabelText('Select Beta').getAttribute('aria-checked')
		).toBe('true');
	});

	it('shows Edit selected but not Delete selected without library:delete', async () => {
		session.me = {
			...session.me!,
			permissions: ['library:read', 'library:edit']
		};
		render(LibraryPage, {}, { wrapper: QueryWrapper });
		expect((await screen.findAllByText('Alpha')).length).toBeGreaterThan(0);

		await fireEvent.click(screen.getByRole('button', { name: 'Bulk edit' }));
		expect(screen.getByRole('button', { name: 'Edit selected' })).toBeTruthy();
		expect(screen.queryByRole('button', { name: 'Delete selected' })).toBeNull();
	});

	it('hides selection without library:edit or library:delete', async () => {
		session.me = { ...session.me!, permissions: ['library:read'] };
		render(LibraryPage, {}, { wrapper: QueryWrapper });
		expect((await screen.findAllByText('Alpha')).length).toBeGreaterThan(0);
		expect(screen.queryByRole('button', { name: 'Bulk edit' })).toBeNull();
	});
});
