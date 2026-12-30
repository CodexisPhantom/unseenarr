// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, fireEvent, render, screen, setup, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { goto } from '$app/navigation';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import type { Show } from '#lib/shows.js';
import type { LanguageProfile, SubtitlesResponse } from '#lib/subtitles.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import { pageState } from '#lib/test-utils/page-state.svelte.js';
import ShowPage from './+page.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('$app/state', async () => {
	const { pageState } = await import('#lib/test-utils/page-state.svelte.js');
	return { page: pageState };
});
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), PATCH: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);
const patch = vi.mocked(api.PATCH);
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
	pageState.params.id = '7';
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
			if (path === '/api/v1/shows/{id}/files') return { data: [], error: undefined };
			if (path === '/api/v1/shows/{id}/subtitles') {
				return { data: { languageProfileId: null, subtitles: [] }, error: undefined };
			}
			if (path === '/api/v1/language-profiles') return { data: [], error: undefined };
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

	it('disables Remove on the primary profile and keeps the dialog open on failure', async () => {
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
			if (path === '/api/v1/shows/{id}/files') return { data: [], error: undefined };
			if (path === '/api/v1/shows/{id}/subtitles') {
				return { data: { languageProfileId: null, subtitles: [] }, error: undefined };
			}
			if (path === '/api/v1/language-profiles') return { data: [], error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		del.mockResolvedValue({
			data: undefined,
			error: { title: 'Conflict', detail: 'The show profile is still in use.' }
		} as never);

		render(ShowPage, {}, { wrapper: QueryWrapper });
		const primaryRow = (await screen.findByText('TV HD')).closest('tr');
		if (!primaryRow) throw new Error('The primary profile row did not render.');
		const primaryRemove = within(primaryRow).getByRole('button', { name: 'Remove' });
		expect((primaryRemove as HTMLButtonElement).disabled).toBe(true);

		const otherRow = (await screen.findByText('Movies HD')).closest('tr');
		if (!otherRow) throw new Error('The second profile row did not render.');
		const otherRemove = within(otherRow).getByRole('button', { name: 'Remove' });
		expect((otherRemove as HTMLButtonElement).disabled).toBe(false);

		await fireEvent.click(otherRemove);
		const dialog = await screen.findByRole('alertdialog');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Remove' }));
		const alert = await within(dialog).findByRole('alert');
		expect(alert.textContent).toContain('The show profile is still in use.');
		expect(screen.getByRole('alertdialog')).toBe(dialog);
	});

	function answerGets() {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/shows/{id}') {
				return { data: show, error: undefined, response: { status: 200 } };
			}
			if (path === '/api/v1/shows/{id}/subtitles') {
				return { data: { languageProfileId: null, subtitles: [] }, error: undefined };
			}
			return { data: [], error: undefined };
		}) as never);
	}

	async function openDelete(client = new QueryClient()) {
		answerGets();
		render(ShowPage, {}, { wrapper: QueryWrapper, wrapperProps: { client } });
		await fireEvent.click(await screen.findByRole('button', { name: 'Delete' }));
		return screen.findByRole('alertdialog');
	}

	it.each([false, true])('deletes the show with deleteFiles=%s', async (deleteFiles) => {
		del.mockResolvedValue({ data: undefined, error: undefined } as never);
		const dialog = await openDelete();
		expect(del).not.toHaveBeenCalled();
		if (deleteFiles) {
			await fireEvent.click(
				within(dialog).getByRole('checkbox', { name: /Also delete the show folder/ })
			);
		}
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() => expect(goto).toHaveBeenCalledWith('/shows'));
		expect(del).toHaveBeenCalledExactlyOnceWith('/api/v1/shows/{id}', {
			params: { path: { id: 7 }, query: { deleteFiles, addImportExclusion: false } }
		});
	});

	it('sends addImportExclusion=true when Exclude from imports is ticked', async () => {
		del.mockResolvedValue({ data: undefined, error: undefined } as never);
		const dialog = await openDelete();
		await fireEvent.click(
			within(dialog).getByRole('checkbox', { name: /Exclude from imports/ })
		);
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() => expect(goto).toHaveBeenCalledWith('/shows'));
		expect(del).toHaveBeenCalledExactlyOnceWith('/api/v1/shows/{id}', {
			params: { path: { id: 7 }, query: { deleteFiles: false, addImportExclusion: true } }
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
		expect(screen.getByRole('alertdialog')).toBe(dialog);
		expect(goto).not.toHaveBeenCalled();
	});

	it('shows the error title when there is no detail', async () => {
		del.mockResolvedValue({ data: undefined, error: { title: 'Forbidden' } } as never);
		const dialog = await openDelete();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		expect(await within(dialog).findByText('Forbidden')).toBeTruthy();
	});

	it('removes the show query and invalidates shows after a delete', async () => {
		del.mockResolvedValue({ data: undefined, error: undefined } as never);
		const client = new QueryClient();
		client.setQueryData(['show', 7], show);
		client.setQueryData(['shows'], [show]);
		const dialog = await openDelete(client);
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() => expect(goto).toHaveBeenCalledWith('/shows'));
		expect(client.getQueryData(['show', 7])).toBeUndefined();
		expect(client.getQueryState(['shows'])?.isInvalidated).toBe(true);
	});

	it('invalidates import exclusions when the show is excluded', async () => {
		del.mockResolvedValue({ data: undefined, error: undefined } as never);
		const client = new QueryClient();
		client.setQueryData(['import-exclusions'], []);
		const dialog = await openDelete(client);
		await fireEvent.click(
			within(dialog).getByRole('checkbox', { name: /Exclude from imports/ })
		);
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() => expect(goto).toHaveBeenCalledWith('/shows'));
		expect(client.getQueryState(['import-exclusions'])?.isInvalidated).toBe(true);
	});

	it('links the exclusion helper text to the checkbox', async () => {
		const dialog = await openDelete();
		const exclude = within(dialog).getByRole('checkbox', { name: /Exclude from imports/ });
		const id = exclude.getAttribute('aria-describedby');
		expect(id).toBe('show-import-exclusion-help');
		const help = dialog.querySelector(`#${id}`)?.textContent?.replace(/\s+/g, ' ');
		expect(help).toContain('not added again from any source');
		expect(help).toContain('manual adds and request fulfilment');
	});

	it('closes without a request when Cancel is clicked', async () => {
		const dialog = await openDelete();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		await vi.waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());
		expect(del).not.toHaveBeenCalled();
	});

	it('resets the checkboxes and error when reopened', async () => {
		del.mockResolvedValue({
			data: undefined,
			error: { title: 'Conflict', detail: 'Still in use.' }
		} as never);
		const dialog = await openDelete();
		const folder = within(dialog).getByRole('checkbox', { name: /Also delete the show folder/ });
		const exclude = within(dialog).getByRole('checkbox', { name: /Exclude from imports/ });
		await fireEvent.click(folder);
		await fireEvent.click(exclude);
		expect(folder.getAttribute('aria-checked')).toBe('true');
		expect(exclude.getAttribute('aria-checked')).toBe('true');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		expect(await within(dialog).findByText('Still in use.')).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		await vi.waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());
		await fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
		const reopened = await screen.findByRole('alertdialog');
		expect(
			within(reopened)
				.getByRole('checkbox', { name: /Also delete the show folder/ })
				.getAttribute('aria-checked')
		).toBe('false');
		expect(
			within(reopened)
				.getByRole('checkbox', { name: /Exclude from imports/ })
				.getAttribute('aria-checked')
		).toBe('false');
		expect(within(reopened).queryByText('Still in use.')).toBeNull();
	});

	it('stays open and blocks dismissal while the delete is pending', async () => {
		let answer!: (value: unknown) => void;
		del.mockReturnValue(new Promise((resolve) => (answer = resolve)) as never);
		const dialog = await openDelete();
		const action = within(dialog).getByRole('button', { name: 'Delete' });
		const cancel = within(dialog).getByRole('button', { name: 'Cancel' });
		const checkboxes = within(dialog).getAllByRole('checkbox');
		await fireEvent.click(action);
		await vi.waitFor(() => expect(action.hasAttribute('disabled')).toBe(true));
		expect(del).toHaveBeenCalledTimes(1);
		expect(cancel.hasAttribute('disabled')).toBe(true);
		expect(checkboxes.every((checkbox) => checkbox.hasAttribute('disabled'))).toBe(true);
		await fireEvent.keyDown(document, { key: 'Escape' });
		expect(dialog.getAttribute('data-state')).toBe('open');
		expect(screen.getByRole('alertdialog')).toBe(dialog);
		await fireEvent.click(action);
		await fireEvent.click(cancel);
		expect(del).toHaveBeenCalledTimes(1);
		answer({ data: undefined, error: undefined });
		await vi.waitFor(() => expect(goto).toHaveBeenCalledWith('/shows'));
	});

	it('hides Delete without library:delete', async () => {
		answerGets();
		if (session.me) session.me.permissions = ['library:read'];
		render(ShowPage, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: /Pilot Show/ });
		expect(screen.queryByRole('button', { name: 'Delete' })).toBeNull();
	});
	const episodeShow: Show = {
		...show,
		seasons: [
			{
				seasonNumber: 1,
				monitored: true,
				episodes: [
					{
						id: 101,
						seasonNumber: 1,
						episodeNumber: 1,
						title: 'Pilot',
						monitored: true,
						airDate: '2020-01-01',
						runtime: 45
					},
					{
						id: 102,
						seasonNumber: 1,
						episodeNumber: 2,
						title: 'Second',
						monitored: true,
						airDate: '2020-01-08',
						runtime: 45
					}
				]
			}
		]
	};
	const episodeFile = {
		id: 55,
		relativePath: 'Season 1/Pilot.S01E01E02.mkv',
		size: 1_073_741_824,
		qualityId: 3,
		releaseGroup: null,
		sceneName: null,
		languages: ['en'],
		showProfileId: 9,
		managed: true,
		episodeIds: [101, 102],
		addedAt: '2026-01-01T00:00:00.000Z'
	};

	function answerEpisodeGets(
		subtitlesData: SubtitlesResponse = { languageProfileId: null, subtitles: [] },
		profiles: LanguageProfile[] = []
	) {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/shows/{id}') {
				return { data: episodeShow, error: undefined, response: { status: 200 } };
			}
			if (path === '/api/v1/shows/{id}/files') {
				return { data: [episodeFile], error: undefined };
			}
			if (path === '/api/v1/quality-profiles') return { data: [], error: undefined };
			if (path === '/api/v1/tags') return { data: [], error: undefined };
			if (path === '/api/v1/shows/{id}/subtitles') {
				return { data: subtitlesData, error: undefined };
			}
			if (path === '/api/v1/language-profiles') return { data: profiles, error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
	}

	it('shows a multi-episode file on each episode and re-grades it', async () => {
		if (session.me) session.me.permissions = [...session.me.permissions, 'library:edit'];
		answerEpisodeGets();
		patch.mockResolvedValue({
			data: { ...episodeFile, qualityId: 7 },
			error: undefined
		} as never);
		render(ShowPage, {}, { wrapper: QueryWrapper });

		const paths = await screen.findAllByText(episodeFile.relativePath);
		expect(paths).toHaveLength(2);
		expect(screen.getAllByText('1.0 GB')).toHaveLength(2);
		const row = paths[0].closest('tr');
		if (!row) throw new Error('The episode row did not render.');
		expect(within(row).getByRole('combobox')).toBeTruthy();

		const trigger = within(row).getByRole('combobox', {
			name: `Quality of ${episodeFile.relativePath}`
		});
		await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
		const option = await screen.findByRole('option', { name: 'Bluray-1080p' });
		await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledExactlyOnceWith('/api/v1/shows/{id}/files/{fid}', {
				params: { path: { id: 7, fid: 55 } },
				body: { qualityId: 7 }
			})
		);
	});

	it('deletes a multi-episode file once after confirmation', async () => {
		answerEpisodeGets();
		del.mockResolvedValue({ data: undefined, error: undefined } as never);
		render(ShowPage, {}, { wrapper: QueryWrapper });

		const paths = await screen.findAllByText(episodeFile.relativePath);
		expect(paths).toHaveLength(2);
		const row = paths[0].closest('tr');
		if (!row) throw new Error('The episode row did not render.');
		await fireEvent.click(within(row).getByRole('button', { name: 'Delete file' }));
		const dialog = await screen.findByRole('alertdialog');
		expect(
			within(dialog).getByText(/It covers 2 episodes and is deleted once for all of them\./)
		).toBeTruthy();
		expect(del).not.toHaveBeenCalled();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() =>
			expect(del).toHaveBeenCalledExactlyOnceWith('/api/v1/shows/{id}/files/{fid}', {
				params: { path: { id: 7, fid: 55 } }
			})
		);
	});

	it('disables the quality select while a re-grade is pending and shows the error near the seasons', async () => {
		if (session.me) session.me.permissions = [...session.me.permissions, 'library:edit'];
		answerEpisodeGets();
		let resolvePatch: (value: unknown) => void = () => {};
		patch.mockReturnValue(
			new Promise<unknown>((resolve) => {
				resolvePatch = resolve;
			}) as never
		);
		render(ShowPage, {}, { wrapper: QueryWrapper });

		const paths = await screen.findAllByText(episodeFile.relativePath);
		const row = paths[0].closest('tr');
		if (!row) throw new Error('The episode row did not render.');
		const trigger = within(row).getByRole('combobox', {
			name: `Quality of ${episodeFile.relativePath}`
		});
		await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
		const option = await screen.findByRole('option', { name: 'Bluray-1080p' });
		await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledExactlyOnceWith('/api/v1/shows/{id}/files/{fid}', {
				params: { path: { id: 7, fid: 55 } },
				body: { qualityId: 7 }
			})
		);
		await vi.waitFor(() => expect(trigger.hasAttribute('disabled')).toBe(true));

		resolvePatch({
			data: undefined,
			error: { title: 'Unprocessable Entity', detail: 'qualityId must be a TV quality' }
		});

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('qualityId must be a TV quality');
		const heading = screen.getByRole('heading', { name: 'Seasons' });
		expect(alert.parentElement).toBe(heading.parentElement);
		await vi.waitFor(() => expect(trigger.hasAttribute('disabled')).toBe(false));
	});

	it('shows Unavailable instead of no file when the file list fails', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/shows/{id}') {
				return { data: episodeShow, error: undefined, response: { status: 200 } };
			}
			if (path === '/api/v1/shows/{id}/files') {
				return {
					data: undefined,
					error: {
						title: 'Internal Server Error',
						detail: 'The episode files could not be loaded.'
					}
				};
			}
			if (path === '/api/v1/quality-profiles') return { data: [], error: undefined };
			if (path === '/api/v1/tags') return { data: [], error: undefined };
			if (path === '/api/v1/shows/{id}/subtitles') {
				return { data: { languageProfileId: null, subtitles: [] }, error: undefined };
			}
			if (path === '/api/v1/language-profiles') return { data: [], error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		render(ShowPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('The episode files could not be loaded.')).toBeTruthy();
		expect(screen.getAllByText('Unavailable')).toHaveLength(2);
		const pilotRow = screen.getByText('Pilot').closest('tr');
		if (!pilotRow) throw new Error('The episode row did not render.');
		expect(within(pilotRow).queryByText('—')).toBeNull();
	});

	it('changes the series type without renaming files', async () => {
		if (session.me) session.me.permissions = [...session.me.permissions, 'library:edit'];
		answerGets();
		const updated = { ...show, seriesType: 'anime' };
		patch.mockResolvedValue({ data: updated, error: undefined } as never);
		render(ShowPage, {}, { wrapper: QueryWrapper });

		const trigger = await screen.findByRole('combobox', { name: 'Series type' });
		expect(trigger.textContent).toContain('Standard');
		await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
		const option = await screen.findByRole('option', { name: 'Anime' });
		await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledExactlyOnceWith('/api/v1/shows/{id}', {
				params: { path: { id: 7 } },
				body: { seriesType: 'anime' }
			})
		);
	});

	it('shows Rename and Move with library:edit and hides them without it', async () => {
		answerGets();
		session.me!.permissions = ['library:read', 'library:edit'];
		render(ShowPage, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: /Pilot Show/ });
		expect(screen.getByRole('button', { name: 'Rename' })).toBeTruthy();
		expect(screen.getByRole('button', { name: 'Move' })).toBeTruthy();

		cleanup();
		answerGets();
		session.me!.permissions = ['library:read'];
		render(ShowPage, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: /Pilot Show/ });
		expect(screen.queryByRole('button', { name: 'Rename' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Move' })).toBeNull();
	});

	const tvSearchResponse = {
		showId: 7,
		episodeId: 101,
		seasonNumber: null,
		qualityProfileId: 11,
		showProfileId: 8,
		indexerErrors: [],
		releases: [
			{
				id: 'rel-1',
				guid: 'rel-1',
				title: 'Pilot.S01E01.1080p',
				indexerId: 1,
				indexerName: 'Indexer',
				sources: [
					{
						id: 'rel-1',
						guid: 'rel-1',
						indexerId: 1,
						indexerName: 'Indexer',
						freeleech: false,
						accepted: true,
						rejections: []
					}
				],
				qualityId: 7,
				qualityName: 'WEBDL-1080p',
				size: 1000,
				seeders: 10,
				leechers: 0,
				publishedAt: null,
				ageHours: 5,
				protocol: 'torrent',
				languages: ['en'],
				releaseGroup: null,
				proper: false,
				repack: false,
				accepted: true,
				rejections: [],
				score: {
					rank: 1,
					qualityRank: 1,
					customFormatScore: 0,
					revision: 1,
					indexerPriority: 25,
					seederScore: 1,
					preferredSizeDistance: null
				},
				episodeIds: [101],
				releaseType: 'episode'
			}
		]
	};

	function answerEpisodeGetsWithReleases() {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/shows/{id}') {
				return { data: episodeShow, error: undefined, response: { status: 200 } };
			}
			if (path === '/api/v1/shows/{id}/files') {
				return { data: [episodeFile], error: undefined };
			}
			if (path === '/api/v1/quality-profiles') {
				return {
					data: [
						{ id: 10, name: 'TV SD', mediaKind: 'show' },
						{ id: 11, name: 'TV HD', mediaKind: 'show' }
					],
					error: undefined
				};
			}
			if (path === '/api/v1/tags') return { data: [], error: undefined };
			if (path === '/api/v1/shows/{id}/subtitles') {
				return { data: { languageProfileId: null, subtitles: [] }, error: undefined };
			}
			if (path === '/api/v1/language-profiles') return { data: [], error: undefined };
			if (
				path === '/api/v1/episodes/{episode_id}/releases' ||
				path === '/api/v1/shows/{id}/seasons/{season_number}/releases'
			) {
				return { data: tvSearchResponse, error: undefined, response: { status: 200 } };
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
	}

	it('hides the search buttons without search:run', async () => {
		answerEpisodeGetsWithReleases();
		session.me!.permissions = ['library:read', 'profiles:read'];
		render(ShowPage, {}, { wrapper: QueryWrapper });
		await screen.findByRole('heading', { name: /Pilot Show/ });

		expect(screen.queryByRole('button', { name: 'Search missing' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Search Season 1 releases' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Search S01E01 releases' })).toBeNull();
	});

	it('starts an automatic search for the whole show with search:run', async () => {
		answerGets();
		session.me!.permissions = ['library:read', 'search:run'];
		post.mockResolvedValue({
			data: { searched: 3, grabbed: 1 },
			error: undefined,
			response: { status: 200 }
		} as never);
		render(ShowPage, {}, { wrapper: QueryWrapper });

		await fireEvent.click(await screen.findByRole('button', { name: 'Search missing' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledExactlyOnceWith('/api/v1/shows/{id}/search', {
				params: { path: { id: 7 } }
			})
		);
		const status = await screen.findByRole('status');
		expect(status.textContent).toBe('Searched 3 searches and grabbed 1 release.');
	});

	it('opens the release search dialog for a season', async () => {
		answerEpisodeGetsWithReleases();
		session.me!.permissions = ['library:read', 'search:run', 'profiles:read', 'release:grab'];
		render(ShowPage, {}, { wrapper: QueryWrapper });

		await fireEvent.click(await screen.findByRole('button', { name: 'Search Season 1 releases' }));
		expect(await screen.findByText('Search releases for Season 1')).toBeTruthy();
		await vi.waitFor(() =>
			expect(get).toHaveBeenCalledWith('/api/v1/shows/{id}/seasons/{season_number}/releases', {
				params: { path: { id: 7, season_number: 1 }, query: { profileId: 11 } }
			})
		);
		expect(await screen.findByText('Pilot.S01E01.1080p')).toBeTruthy();
		expect(screen.getByRole('button', { name: 'Grab Pilot.S01E01.1080p' })).toBeTruthy();
	});

	it('opens the release search dialog for an episode', async () => {
		answerEpisodeGetsWithReleases();
		session.me!.permissions = ['library:read', 'search:run', 'profiles:read'];
		render(ShowPage, {}, { wrapper: QueryWrapper });

		await fireEvent.click(await screen.findByRole('button', { name: 'Search S01E01 releases' }));
		expect(await screen.findByText('Search releases for S01E01 Pilot')).toBeTruthy();
		await vi.waitFor(() =>
			expect(get).toHaveBeenCalledWith('/api/v1/episodes/{episode_id}/releases', {
				params: { path: { episode_id: 101 }, query: { profileId: 11 } }
			})
		);
	});

	it('clears search state on show navigation and ignores a late search result', async () => {
		answerGets();
		session.me!.permissions = ['library:read', 'search:run'];
		let resolveSearch!: (value: unknown) => void;
		post.mockImplementation(
			() =>
				new Promise((resolve) => {
					resolveSearch = resolve;
				}) as never
		);
		render(ShowPage, {}, { wrapper: QueryWrapper });

		await fireEvent.click(await screen.findByRole('button', { name: 'Search missing' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledExactlyOnceWith('/api/v1/shows/{id}/search', {
				params: { path: { id: 7 } }
			})
		);
		pageState.params.id = '8';
		await vi.waitFor(() => expect(screen.queryByRole('button', { name: 'Searching…' })).toBeNull());
		resolveSearch({
			data: { searched: 2, grabbed: 0 },
			error: undefined,
			response: { status: 200 }
		});
		await new Promise((resolve) => setTimeout(resolve, 20));
		expect(screen.queryByRole('status')).toBeNull();
	});

	it('clears a failed search message when navigating to another show', async () => {
		answerGets();
		session.me!.permissions = ['library:read', 'search:run'];
		post.mockResolvedValue({
			data: undefined,
			error: { title: 'Conflict', detail: 'The search failed.' },
			response: { status: 409 }
		} as never);
		render(ShowPage, {}, { wrapper: QueryWrapper });

		await fireEvent.click(await screen.findByRole('button', { name: 'Search missing' }));
		expect(await screen.findByText('The search failed.')).toBeTruthy();
		pageState.params.id = '8';
		await vi.waitFor(() => expect(screen.queryByText('The search failed.')).toBeNull());
	});

	it('closes subtitle dialogs and reloads subtitles when navigating to another show', async () => {
		session.me!.permissions = ['library:read', 'subtitles:manage'];
		answerEpisodeGets({
			languageProfileId: null,
			subtitles: [
				{
					id: 11,
					movieFileId: null,
					episodeFileId: 55,
					language: 'en',
					kind: 'normal',
					relativePath: 'Season 1/Pilot.en.srt',
					provider: 'opensubtitles',
					score: 88,
					addedAt: '2026-01-01T00:00:00.000Z'
				}
			]
		});
		render(ShowPage, {}, { wrapper: QueryWrapper });

		await fireEvent.click(
			await screen.findByRole('button', { name: 'Delete subtitle Season 1/Pilot.en.srt' })
		);
		expect(await screen.findByRole('alertdialog')).toBeTruthy();
		pageState.params.id = '8';
		await vi.waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());
		await vi.waitFor(() =>
			expect(get).toHaveBeenCalledWith('/api/v1/shows/{id}/subtitles', {
				params: { path: { id: 8 } }
			})
		);
	});

	it('shows missing subtitle languages on each episode', async () => {
		const profile: LanguageProfile = {
			id: 3,
			name: 'English and French',
			items: [
				{ language: 'en', kind: 'normal' },
				{ language: 'fr', kind: 'normal' }
			],
			cutoff: null,
			createdAt: '2026-01-01T00:00:00Z',
			updatedAt: '2026-01-01T00:00:00Z'
		};
		answerEpisodeGets(
			{
				languageProfileId: 3,
				subtitles: [
					{
						id: 1,
						movieFileId: null,
						episodeFileId: 55,
						language: 'en',
						kind: 'normal',
						relativePath: 'Season 1/Pilot.en.srt',
						provider: null,
						score: null,
						addedAt: '2026-01-01T00:00:00.000Z'
					}
				]
			},
			[profile]
		);
		render(ShowPage, {}, { wrapper: QueryWrapper });

		const paths = await screen.findAllByText(episodeFile.relativePath);
		const row = paths[0]?.closest('tr');
		if (!row) throw new Error('The episode row did not render.');
		expect(await within(row).findByText('Missing subtitles:')).toBeTruthy();
		expect(within(row).getByText('fr')).toBeTruthy();
		expect(within(row).queryByText('en', { selector: '[data-slot="badge"]' })).toBeNull();
	});

	it('lists, scans and deletes subtitles from the show page', async () => {
		session.me!.permissions = ['library:read', 'subtitles:manage'];
		answerEpisodeGets({
			languageProfileId: null,
			subtitles: [
				{
					id: 11,
					movieFileId: null,
					episodeFileId: 55,
					language: 'en',
					kind: 'normal',
					relativePath: 'Season 1/Pilot.en.srt',
					provider: 'opensubtitles',
					score: 88,
					addedAt: '2026-01-01T00:00:00.000Z'
				}
			]
		});
		del.mockResolvedValue({ data: undefined, error: undefined } as never);
		post.mockResolvedValue({
			data: { languageProfileId: null, subtitles: [] },
			error: undefined
		} as never);
		render(ShowPage, {}, { wrapper: QueryWrapper });

		expect(await screen.findByRole('heading', { name: 'Subtitles' })).toBeTruthy();
		await fireEvent.click(
			await screen.findByRole('button', { name: 'Delete subtitle Season 1/Pilot.en.srt' })
		);
		const dialog = await screen.findByRole('alertdialog');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() =>
			expect(del).toHaveBeenCalledExactlyOnceWith('/api/v1/shows/{id}/subtitles/{sid}', {
				params: { path: { id: 7, sid: 11 } }
			})
		);
		expect(await screen.findByText('Deleted Season 1/Pilot.en.srt.')).toBeTruthy();

		await fireEvent.click(await screen.findByRole('button', { name: 'Scan for subtitles' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledExactlyOnceWith('/api/v1/shows/{id}/subtitles/scan', {
				params: { path: { id: 7 } }
			})
		);
	});
});
