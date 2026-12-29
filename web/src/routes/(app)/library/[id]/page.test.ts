// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import type { Movie, MovieFile } from '#lib/library.js';
import { session } from '#lib/session.svelte.js';
import { pageState } from '#lib/test-utils/page-state.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import MoviePage from './+page.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('$app/state', async () => {
	const { pageState } = await import('#lib/test-utils/page-state.svelte.js');
	return { page: pageState };
});
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), PATCH: vi.fn(), PUT: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);
const del = vi.mocked(api.DELETE);

const movie: Movie = {
	id: 4,
	tmdbId: 603,
	title: 'The Matrix',
	sortTitle: 'matrix',
	originalTitle: null,
	year: 1999,
	monitored: true,
	minimumAvailability: 'released',
	status: 'released',
	tags: [],
	posterPath: null,
	overview: null,
	folderName: 'The Matrix (1999)',
	rootFolderId: 1,
	addedAt: '2026-01-01T00:00:00.000Z',
	updatedAt: '2026-01-01T00:00:00.000Z',
	profiles: [
		{ id: 21, qualityProfileId: 10, isPrimary: true, fileId: 31 },
		{ id: 22, qualityProfileId: 12, isPrimary: false, fileId: null }
	]
};

const files: MovieFile[] = [
	{
		id: 31,
		relativePath: 'The Matrix (1999)/The.Matrix.1999.mkv',
		size: 2_000_000_000,
		qualityId: 7,
		languages: ['en'],
		managed: true,
		movieProfileId: 21,
		addedAt: '2026-01-01T00:00:00.000Z'
	},
	{
		id: 32,
		relativePath: 'The Matrix (1999)/extra.mkv',
		size: 500_000_000,
		qualityId: 7,
		languages: ['en'],
		managed: false,
		addedAt: '2026-01-01T00:00:00.000Z'
	}
];

const qualityProfiles = [
	{ id: 10, name: 'Movies HD', mediaKind: 'movie' },
	{ id: 12, name: 'Movies 4K', mediaKind: 'movie' },
	{ id: 14, name: 'Movies HDR', mediaKind: 'movie' },
	{ id: 13, name: 'TV HD', mediaKind: 'show' }
];

function answerGets(
	overrides: {
		movie?: Movie;
		files?: MovieFile[];
		profiles?: typeof qualityProfiles;
	} = {}
) {
	const movieData = overrides.movie ?? movie;
	const fileData = overrides.files ?? files;
	const profileData = overrides.profiles ?? qualityProfiles;
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/movies/{id}') {
			return { data: movieData, error: undefined, response: { status: 200 } };
		}
		if (path === '/api/v1/movies/{id}/files') return { data: fileData, error: undefined };
		if (path === '/api/v1/quality-profiles') return { data: profileData, error: undefined };
		if (path === '/api/v1/tags') return { data: [], error: undefined };
		if (path === '/api/v1/movies/{id}/subtitles') {
			return { data: { languageProfileId: null, subtitles: [] }, error: undefined };
		}
		if (path === '/api/v1/movies/{id}/files/{fid}/subtitles/search') {
			return { data: [], error: undefined };
		}
		if (path === '/api/v1/language-profiles') return { data: [], error: undefined };
		if (path === '/api/v1/queue') return { data: [], error: undefined };
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
}

beforeEach(async () => {
	await setup();
	pageState.params.id = '4';
	answerGets();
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
		permissions: ['library:read', 'profiles:read'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('MoviePage', () => {
	it('adds a second quality profile from the page', async () => {
		session.me!.permissions = [...session.me!.permissions, 'library:add'];
		const updated: Movie = {
			...movie,
			profiles: [...movie.profiles, { id: 23, qualityProfileId: 14, isPrimary: false, fileId: null }]
		};
		post.mockResolvedValue({ data: updated, error: undefined } as never);

		render(MoviePage, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: /The Matrix/ });

		const trigger = await screen.findByRole('combobox', { name: 'Quality profile to add' });
		await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
		expect(screen.getByRole('option', { name: 'Movies HDR' })).toBeTruthy();
		expect(screen.queryByRole('option', { name: 'Movies 4K' })).toBeNull();
		expect(screen.queryByRole('option', { name: 'Movies HD' })).toBeNull();
		expect(screen.queryByRole('option', { name: 'TV HD' })).toBeNull();
		const option = screen.getByRole('option', { name: 'Movies HDR' });
		await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });

		const add = screen.getByRole('button', { name: 'Add profile' }) as HTMLButtonElement;
		await vi.waitFor(() => expect(add.disabled).toBe(false));
		await fireEvent.click(add);
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/movies/{id}/profiles', {
				params: { path: { id: 4 } },
				body: { qualityProfileId: 14 }
			})
		);
	});

	it('asks for confirmation before removing a quality profile', async () => {
		session.me!.permissions = [...session.me!.permissions, 'library:delete'];
		del.mockResolvedValue({ data: undefined, error: undefined } as never);

		render(MoviePage, {}, { wrapper: QueryWrapper });
		const label = await screen.findByText('Movies 4K');
		const row = label.closest('tr');
		if (!row) throw new Error('The profile row did not render.');

		await fireEvent.click(within(row).getByRole('button', { name: 'Remove' }));
		expect(del).not.toHaveBeenCalled();
		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Remove Movies 4K from this movie?')).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		expect(del).not.toHaveBeenCalled();

		await fireEvent.click(within(row).getByRole('button', { name: 'Remove' }));
		const confirming = await screen.findByRole('alertdialog');
		await fireEvent.click(within(confirming).getByRole('button', { name: 'Remove' }));
		await vi.waitFor(() =>
			expect(del).toHaveBeenCalledWith('/api/v1/movies/{id}/profiles/{pid}', {
				params: { path: { id: 4, pid: 22 } }
			})
		);
	});

	it('asks for confirmation before deleting a movie file', async () => {
		session.me!.permissions = [...session.me!.permissions, 'library:delete'];
		del.mockResolvedValue({ data: undefined, error: undefined } as never);

		render(MoviePage, {}, { wrapper: QueryWrapper });
		const path = await screen.findByText(files[0]!.relativePath);
		const row = path.closest('tr');
		if (!row) throw new Error('The profile row did not render.');

		await fireEvent.click(within(row).getByRole('button', { name: 'Delete file' }));
		expect(del).not.toHaveBeenCalled();
		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Delete this movie file?')).toBeTruthy();
		expect(within(dialog).getByText(files[0]!.relativePath)).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		expect(del).not.toHaveBeenCalled();

		await fireEvent.click(within(row).getByRole('button', { name: 'Delete file' }));
		const confirming = await screen.findByRole('alertdialog');
		await fireEvent.click(within(confirming).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() =>
			expect(del).toHaveBeenCalledExactlyOnceWith('/api/v1/movies/{id}/files/{fid}', {
				params: { path: { id: 4, fid: 31 } }
			})
		);
	});

	it('deletes an unmanaged movie file after confirmation', async () => {
		session.me!.permissions = [...session.me!.permissions, 'library:delete'];
		del.mockResolvedValue({ data: undefined, error: undefined } as never);

		render(MoviePage, {}, { wrapper: QueryWrapper });
		const path = await screen.findByText(files[1]!.relativePath);
		const row = path.closest('tr');
		if (!row) throw new Error('The unmanaged file row did not render.');

		await fireEvent.click(within(row).getByRole('button', { name: 'Delete file' }));
		const dialog = await screen.findByRole('alertdialog');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() =>
			expect(del).toHaveBeenCalledExactlyOnceWith('/api/v1/movies/{id}/files/{fid}', {
				params: { path: { id: 4, fid: 32 } }
			})
		);
	});

	it('starts an automatic search now and reports the summary', async () => {
		session.me!.permissions = [...session.me!.permissions, 'search:run'];
		post.mockResolvedValue({ data: { searched: 2, grabbed: 1 }, error: undefined } as never);

		render(MoviePage, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: /The Matrix/ });

		await fireEvent.click(screen.getByRole('button', { name: 'Search now' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledExactlyOnceWith('/api/v1/movies/{id}/search', {
				params: { path: { id: 4 } }
			})
		);
		expect((await screen.findByRole('status')).textContent).toContain(
			'Searched 2 profiles and grabbed 1 release.'
		);
	});

	it('shows the search now error without closing the page', async () => {
		session.me!.permissions = [...session.me!.permissions, 'search:run'];
		post.mockResolvedValue({
			data: undefined,
			error: { title: 'Forbidden', detail: 'Missing permission search:run.' }
		} as never);

		render(MoviePage, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: /The Matrix/ });

		await fireEvent.click(screen.getByRole('button', { name: 'Search now' }));
		expect((await screen.findByRole('alert')).textContent).toContain(
			'Missing permission search:run.'
		);
	});

	it('keeps the remove-profile dialog open with the error when removal fails', async () => {
		session.me!.permissions = [...session.me!.permissions, 'library:delete'];
		del.mockResolvedValue({
			data: undefined,
			error: { title: 'Conflict', detail: 'The profile is still in use.' }
		} as never);

		render(MoviePage, {}, { wrapper: QueryWrapper });
		const row = (await screen.findByText('Movies 4K')).closest('tr');
		if (!row) throw new Error('The profile row did not render.');
		await fireEvent.click(within(row).getByRole('button', { name: 'Remove' }));
		const dialog = await screen.findByRole('alertdialog');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Remove' }));

		const alert = await within(dialog).findByRole('alert');
		expect(alert.textContent).toContain('The profile is still in use.');
		expect(screen.getByRole('alertdialog')).toBe(dialog);
	});

	it('keeps the delete-file dialog open with the error when deletion fails', async () => {
		session.me!.permissions = [...session.me!.permissions, 'library:delete'];
		del.mockResolvedValue({
			data: undefined,
			error: { title: 'Conflict', detail: 'The file is in use.' }
		} as never);

		render(MoviePage, {}, { wrapper: QueryWrapper });
		const path = await screen.findByText(files[0]!.relativePath);
		const row = path.closest('tr');
		if (!row) throw new Error('The profile row did not render.');
		await fireEvent.click(within(row).getByRole('button', { name: 'Delete file' }));
		const dialog = await screen.findByRole('alertdialog');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));

		const alert = await within(dialog).findByRole('alert');
		expect(alert.textContent).toContain('The file is in use.');
		expect(screen.getByRole('alertdialog')).toBe(dialog);
	});

	it('reports an error when adding a profile fails', async () => {
		session.me!.permissions = [...session.me!.permissions, 'library:add'];
		post.mockResolvedValue({
			data: undefined,
			error: { title: 'Conflict', detail: 'The profile is already attached.' }
		} as never);

		render(MoviePage, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: /The Matrix/ });
		const trigger = await screen.findByRole('combobox', { name: 'Quality profile to add' });
		await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
		const option = await screen.findByRole('option', { name: 'Movies HDR' });
		await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.click(screen.getByRole('button', { name: 'Add profile' }));

		expect((await screen.findByRole('alert')).textContent).toContain(
			'The profile is already attached.'
		);
	});

	it('disables Remove on the primary profile and when only one profile remains', async () => {
		session.me!.permissions = [...session.me!.permissions, 'library:delete'];
		render(MoviePage, {}, { wrapper: QueryWrapper });
		const primaryRow = (await screen.findByText('Movies HD')).closest('tr');
		if (!primaryRow) throw new Error('The primary profile row did not render.');
		const primaryRemove = within(primaryRow).getByRole('button', { name: 'Remove' });
		expect((primaryRemove as HTMLButtonElement).disabled).toBe(true);

		const otherRow = (await screen.findByText('Movies 4K')).closest('tr');
		if (!otherRow) throw new Error('The second profile row did not render.');
		const otherRemove = within(otherRow).getByRole('button', { name: 'Remove' });
		expect((otherRemove as HTMLButtonElement).disabled).toBe(false);

		cleanup();
		answerGets({
			movie: { ...movie, profiles: [{ ...movie.profiles[0]!, isPrimary: false }] }
		});
		render(MoviePage, {}, { wrapper: QueryWrapper });
		const lastRow = (await screen.findByText('Movies HD')).closest('tr');
		if (!lastRow) throw new Error('The last profile row did not render.');
		const lastRemove = within(lastRow).getByRole('button', { name: 'Remove' });
		expect((lastRemove as HTMLButtonElement).disabled).toBe(true);
	});

	it('shows a profiles:read hint with library:add but without profiles:read', async () => {
		session.me!.permissions = ['library:read', 'library:add'];

		render(MoviePage, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: /The Matrix/ });

		expect(
			screen.getByText('Adding a profile needs the profiles:read permission.')
		).toBeTruthy();
		expect(screen.queryByRole('button', { name: 'Add profile' })).toBeNull();
	});

	it.each([
		['library:add', ['Add profile']],
		['library:edit', ['Rename', 'Move', 'Edit', 'Make primary']],
		['library:delete', ['Delete', 'Delete file', 'Remove']],
		['search:run', ['Search', 'Search now']]
	] as const)(
		'shows only the %s actions when it is the only action permission',
		async (permission, shown) => {
			session.me!.permissions = ['library:read', 'profiles:read', permission];
			const all = [
				'Add profile',
				'Rename',
				'Move',
				'Edit',
				'Delete',
				'Delete file',
				'Remove',
				'Make primary',
				'Search',
				'Search now'
			];

			render(MoviePage, {}, { wrapper: QueryWrapper });
			await screen.findByRole('heading', { name: /The Matrix/ });
			const shownNames: readonly string[] = shown;
			for (const name of shownNames) {
				await vi.waitFor(() =>
					expect(screen.queryAllByRole('button', { name }).length).toBeGreaterThan(0)
				);
			}
			for (const name of all) {
				if (shownNames.includes(name)) {
					expect(screen.queryAllByRole('button', { name }).length).toBeGreaterThan(0);
				} else {
					expect(screen.queryAllByRole('button', { name })).toHaveLength(0);
				}
			}
		}
	);

	it('hides each action without its permission', async () => {
		render(MoviePage, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: /The Matrix/ });

		expect(screen.queryByRole('button', { name: 'Add profile' })).toBeNull();
		expect(screen.queryByRole('combobox', { name: 'Quality profile to add' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Remove' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Delete file' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Search now' })).toBeNull();
	});

	it('closes the subtitle dialog when navigating to another movie', async () => {
		session.me!.permissions = [...session.me!.permissions, 'subtitles:manage'];

		render(MoviePage, {}, { wrapper: QueryWrapper });
		await fireEvent.click(
			await screen.findByRole('button', {
				name: 'Search subtitles for The Matrix (1999)/The.Matrix.1999.mkv'
			})
		);
		expect(await screen.findByRole('heading', { name: 'Search subtitles' })).toBeTruthy();
		pageState.params.id = '5';
		await vi.waitFor(() =>
			expect(screen.queryByRole('heading', { name: 'Search subtitles' })).toBeNull()
		);
		await vi.waitFor(() =>
			expect(get).toHaveBeenCalledWith('/api/v1/movies/{id}/subtitles', {
				params: { path: { id: 5 } }
			})
		);
	});
});
