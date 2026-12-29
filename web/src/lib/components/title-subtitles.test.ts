// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, fireEvent, render, screen, setup, within } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import TitleSubtitles from '#lib/components/title-subtitles.svelte';
import { session, type Permission } from '#lib/session.svelte.js';
import type {
	LanguageProfile,
	MovieSubtitles,
	ShowSubtitles,
	Subtitle,
	SubtitleCandidate,
	SubtitlesResponse
} from '#lib/subtitles.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), PUT: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);
const put = vi.mocked(api.PUT);
const del = vi.mocked(api.DELETE);

const addedAt = '2026-12-05T23:30:00.000Z';

const movieSubtitles: MovieSubtitles = {
	languageProfileId: null,
	subtitles: [
		{
			id: 1,
			movieFileId: 1,
			episodeFileId: null,
			language: 'en',
			kind: 'normal',
			relativePath: 'Movie.en.srt',
			provider: 'opensubtitles',
			score: 95,
			addedAt
		}
	]
};

const showSubtitles: ShowSubtitles = {
	languageProfileId: 3,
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
			addedAt
		}
	]
};

const languageProfiles: LanguageProfile[] = [
	{
		id: 3,
		name: 'English and French',
		items: [
			{ language: 'en', kind: 'normal' },
			{ language: 'fr', kind: 'normal' }
		],
		cutoff: null,
		createdAt: '2026-01-01T00:00:00Z',
		updatedAt: '2026-01-01T00:00:00Z'
	},
	{
		id: 4,
		name: 'German',
		items: [{ language: 'de', kind: 'normal' }],
		cutoff: null,
		createdAt: '2026-01-01T00:00:00Z',
		updatedAt: '2026-01-01T00:00:00Z'
	}
];

const showFiles = [{ id: 55, relativePath: 'Season 1/Pilot.S01E01.mkv' }];

const candidate: SubtitleCandidate = {
	providerId: '12345',
	language: 'fr',
	kind: 'normal',
	release: 'Pilot.S01E01.WEB-DL',
	score: 92,
	hashMatch: true,
	trusted: true,
	downloadCount: 42,
	rating: 4.666,
	machineTranslated: false
};

function signIn(permissions: Permission[] = ['library:read']) {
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
		permissions,
		scopedPermissions: permissions.map((permission) => ({ permission, libraryIds: null }))
	};
}

function answerGets(
	subtitles: SubtitlesResponse = showSubtitles,
	profiles: LanguageProfile[] = languageProfiles
) {
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/movies/{id}/subtitles' || path === '/api/v1/shows/{id}/subtitles') {
			return { data: subtitles, error: undefined };
		}
		if (path === '/api/v1/language-profiles') return { data: profiles, error: undefined };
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

describe('TitleSubtitles', () => {
	it('shows when a movie subtitle was added in local time', async () => {
		signIn();
		answerGets(movieSubtitles);

		render(
			TitleSubtitles,
			{ kind: 'movie', id: 1, files: [{ id: 1, relativePath: 'Movie.mkv' }] },
			{ wrapper: QueryWrapper }
		);

		expect(await screen.findByText(new Date(addedAt).toLocaleString())).toBeTruthy();
		expect(get).toHaveBeenCalledWith('/api/v1/movies/{id}/subtitles', {
			params: { path: { id: 1 } }
		});
	});

	it('lists show subtitles by episode file with the manage controls', async () => {
		signIn(['library:read', 'subtitles:manage']);
		answerGets();

		render(TitleSubtitles, { kind: 'show', id: 7, files: showFiles }, { wrapper: QueryWrapper });

		const subtitle = await screen.findByText('Season 1/Pilot.en.srt');
		const row = subtitle.closest('tr');
		if (!row) throw new Error('The subtitle row did not render.');
		expect(within(row).getByText('Season 1/Pilot.S01E01.mkv')).toBeTruthy();
		expect(screen.getByRole('columnheader', { name: 'Episode file' })).toBeTruthy();
		expect(screen.getByRole('button', { name: 'Scan for subtitles' })).toBeTruthy();
		expect(
			screen.getByRole('button', { name: 'Search subtitles for Season 1/Pilot.S01E01.mkv' })
		).toBeTruthy();
		expect(get).toHaveBeenCalledWith('/api/v1/shows/{id}/subtitles', {
			params: { path: { id: 7 } }
		});
	});

	it('hides subtitle controls without subtitles:manage', async () => {
		signIn();
		answerGets();

		render(TitleSubtitles, { kind: 'show', id: 7, files: showFiles }, { wrapper: QueryWrapper });

		expect(await screen.findByText('Season 1/Pilot.en.srt')).toBeTruthy();
		expect(screen.queryByRole('button', { name: 'Scan for subtitles' })).toBeNull();
		expect(screen.queryByRole('button', { name: /Delete subtitle/ })).toBeNull();
		expect(screen.queryByRole('button', { name: /Search subtitles for/ })).toBeNull();
	});

	it('scans subtitles for the show', async () => {
		signIn(['library:read', 'subtitles:manage']);
		answerGets({ ...showSubtitles, subtitles: [] });
		post.mockResolvedValue({
			data: { languageProfileId: 3, subtitles: [] },
			error: undefined
		} as never);

		render(TitleSubtitles, { kind: 'show', id: 7, files: showFiles }, { wrapper: QueryWrapper });

		await fireEvent.click(await screen.findByRole('button', { name: 'Scan for subtitles' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledExactlyOnceWith('/api/v1/shows/{id}/subtitles/scan', {
				params: { path: { id: 7 } }
			})
		);
		expect((await screen.findByRole('status')).textContent).toBe(
			'Scan finished, no subtitles found.'
		);
	});

	it('sets the show language profile', async () => {
		signIn(['library:read', 'subtitles:manage']);
		answerGets();
		put.mockResolvedValue({
			data: { ...showSubtitles, languageProfileId: 4 },
			error: undefined
		} as never);

		render(TitleSubtitles, { kind: 'show', id: 7, files: showFiles }, { wrapper: QueryWrapper });

		const trigger = await screen.findByRole('combobox', { name: 'Language profile' });
		expect(trigger.textContent).toContain('English and French');
		await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
		const option = await screen.findByRole('option', { name: 'German' });
		await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledExactlyOnceWith('/api/v1/shows/{id}/language-profile', {
				params: { path: { id: 7 } },
				body: { languageProfileId: 4 }
			})
		);
		await vi.waitFor(() => expect(trigger.textContent).toContain('German'));
	});

	it('searches and downloads a subtitle for an episode file', async () => {
		signIn(['library:read', 'subtitles:manage']);
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/shows/{id}/subtitles') {
				return { data: showSubtitles, error: undefined };
			}
			if (path === '/api/v1/language-profiles') {
				return { data: languageProfiles, error: undefined };
			}
			if (path === '/api/v1/shows/{id}/files/{fid}/subtitles/search') {
				return { data: [candidate], error: undefined };
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		const downloaded: Subtitle = {
			id: 12,
			movieFileId: null,
			episodeFileId: 55,
			language: 'fr',
			kind: 'normal',
			relativePath: 'Season 1/Pilot.fr.srt',
			provider: 'opensubtitles',
			score: 92,
			addedAt
		};
		post.mockResolvedValue({ data: downloaded, error: undefined } as never);

		render(TitleSubtitles, { kind: 'show', id: 7, files: showFiles }, { wrapper: QueryWrapper });

		await fireEvent.click(
			await screen.findByRole('button', {
				name: 'Search subtitles for Season 1/Pilot.S01E01.mkv'
			})
		);
		expect(await screen.findByText('Pilot.S01E01.WEB-DL')).toBeTruthy();
		expect(get).toHaveBeenCalledWith('/api/v1/shows/{id}/files/{fid}/subtitles/search', {
			params: { path: { id: 7, fid: 55 }, query: {} }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Download Pilot.S01E01.WEB-DL' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledExactlyOnceWith(
				'/api/v1/shows/{id}/files/{fid}/subtitles/download',
				{
					params: { path: { id: 7, fid: 55 } },
					body: { providerId: '12345', language: 'fr', kind: 'normal' }
				}
			)
		);
		expect(await screen.findByText('Downloaded Season 1/Pilot.fr.srt.')).toBeTruthy();
	});

	it('deletes a show subtitle after confirmation', async () => {
		signIn(['library:read', 'subtitles:manage']);
		answerGets();
		del.mockResolvedValue({ data: undefined, error: undefined } as never);

		render(TitleSubtitles, { kind: 'show', id: 7, files: showFiles }, { wrapper: QueryWrapper });

		await fireEvent.click(
			await screen.findByRole('button', { name: 'Delete subtitle Season 1/Pilot.en.srt' })
		);
		expect(del).not.toHaveBeenCalled();
		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Delete this subtitle?')).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() =>
			expect(del).toHaveBeenCalledExactlyOnceWith('/api/v1/shows/{id}/subtitles/{sid}', {
				params: { path: { id: 7, sid: 11 } }
			})
		);
		expect(await screen.findByText('Deleted Season 1/Pilot.en.srt.')).toBeTruthy();
	});

	it('scans subtitles for the movie', async () => {
		signIn(['library:read', 'subtitles:manage']);
		answerGets({ ...movieSubtitles, subtitles: [] });
		post.mockResolvedValue({
			data: { languageProfileId: null, subtitles: [] },
			error: undefined
		} as never);

		render(
			TitleSubtitles,
			{ kind: 'movie', id: 1, files: [{ id: 1, relativePath: 'Movie.mkv' }] },
			{ wrapper: QueryWrapper }
		);

		await fireEvent.click(await screen.findByRole('button', { name: 'Scan for subtitles' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledExactlyOnceWith('/api/v1/movies/{id}/subtitles/scan', {
				params: { path: { id: 1 } }
			})
		);
		expect((await screen.findByRole('status')).textContent).toBe(
			'Scan finished, no subtitles found.'
		);
	});

	it('sets the movie language profile', async () => {
		signIn(['library:read', 'subtitles:manage']);
		answerGets(movieSubtitles);
		put.mockResolvedValue({
			data: { ...movieSubtitles, languageProfileId: 4 },
			error: undefined
		} as never);

		render(
			TitleSubtitles,
			{ kind: 'movie', id: 1, files: [{ id: 1, relativePath: 'Movie.mkv' }] },
			{ wrapper: QueryWrapper }
		);

		const trigger = await screen.findByRole('combobox', { name: 'Language profile' });
		expect(trigger.textContent).toContain('No subtitles wanted');
		await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
		const option = await screen.findByRole('option', { name: 'German' });
		await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
		await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledExactlyOnceWith('/api/v1/movies/{id}/language-profile', {
				params: { path: { id: 1 } },
				body: { languageProfileId: 4 }
			})
		);
		await vi.waitFor(() => expect(trigger.textContent).toContain('German'));
	});

	it('searches and downloads a subtitle for a movie file', async () => {
		signIn(['library:read', 'subtitles:manage']);
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/movies/{id}/subtitles') {
				return { data: movieSubtitles, error: undefined };
			}
			if (path === '/api/v1/language-profiles') {
				return { data: languageProfiles, error: undefined };
			}
			if (path === '/api/v1/movies/{id}/files/{fid}/subtitles/search') {
				return { data: [candidate], error: undefined };
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		const downloaded: Subtitle = {
			id: 2,
			movieFileId: 1,
			episodeFileId: null,
			language: 'fr',
			kind: 'normal',
			relativePath: 'Movie.fr.srt',
			provider: 'opensubtitles',
			score: 92,
			addedAt
		};
		post.mockResolvedValue({ data: downloaded, error: undefined } as never);

		render(
			TitleSubtitles,
			{ kind: 'movie', id: 1, files: [{ id: 1, relativePath: 'Movie.mkv' }] },
			{ wrapper: QueryWrapper }
		);

		await fireEvent.click(
			await screen.findByRole('button', { name: 'Search subtitles for Movie.mkv' })
		);
		expect(await screen.findByText('Pilot.S01E01.WEB-DL')).toBeTruthy();
		expect(get).toHaveBeenCalledWith('/api/v1/movies/{id}/files/{fid}/subtitles/search', {
			params: { path: { id: 1, fid: 1 }, query: {} }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Download Pilot.S01E01.WEB-DL' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledExactlyOnceWith(
				'/api/v1/movies/{id}/files/{fid}/subtitles/download',
				{
					params: { path: { id: 1, fid: 1 } },
					body: { providerId: '12345', language: 'fr', kind: 'normal' }
				}
			)
		);
		expect(await screen.findByText('Downloaded Movie.fr.srt.')).toBeTruthy();
	});

	it('deletes a movie subtitle after confirmation', async () => {
		signIn(['library:read', 'subtitles:manage']);
		answerGets(movieSubtitles);
		del.mockResolvedValue({ data: undefined, error: undefined } as never);

		render(
			TitleSubtitles,
			{ kind: 'movie', id: 1, files: [{ id: 1, relativePath: 'Movie.mkv' }] },
			{ wrapper: QueryWrapper }
		);

		await fireEvent.click(await screen.findByRole('button', { name: 'Delete subtitle Movie.en.srt' }));
		const dialog = await screen.findByRole('alertdialog');
		expect(within(dialog).getByText('Delete this subtitle?')).toBeTruthy();
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() =>
			expect(del).toHaveBeenCalledExactlyOnceWith('/api/v1/movies/{id}/subtitles/{sid}', {
				params: { path: { id: 1, sid: 1 } }
			})
		);
		expect(await screen.findByText('Deleted Movie.en.srt.')).toBeTruthy();
	});

	it('shows field errors from the subtitles endpoint', async () => {
		signIn();
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/shows/{id}/subtitles') {
				return {
					data: undefined,
					error: {
						errors: [{ field: 'languageProfileId', message: 'Unknown language profile.' }]
					}
				};
			}
			if (path === '/api/v1/language-profiles') return { data: [], error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);

		render(TitleSubtitles, { kind: 'show', id: 7, files: showFiles }, { wrapper: QueryWrapper });
		expect(await screen.findByText('languageProfileId: Unknown language profile.')).toBeTruthy();
		await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(2));
	});

	it('writes an in-flight scan to the title that started it', async () => {
		signIn(['library:read', 'subtitles:manage']);
		const movieOne: MovieSubtitles = { languageProfileId: null, subtitles: [] };
		const movieTwo: MovieSubtitles = { languageProfileId: null, subtitles: [] };
		get.mockImplementation((async (path: string, options?: { params?: { path?: { id?: number } } }) => {
			if (path === '/api/v1/movies/{id}/subtitles') {
				return {
					data: options?.params?.path?.id === 2 ? movieTwo : movieOne,
					error: undefined
				};
			}
			if (path === '/api/v1/language-profiles') {
				return { data: languageProfiles, error: undefined };
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		let resolveScan!: (value: unknown) => void;
		post.mockImplementation(
			() =>
				new Promise((resolve) => {
					resolveScan = resolve;
				}) as never
		);
		const client = new QueryClient();
		const view = render(
			TitleSubtitles,
			{ kind: 'movie', id: 1, files: [{ id: 1, relativePath: 'Movie.mkv' }] },
			{ wrapper: QueryWrapper, wrapperProps: { client } }
		);

		await fireEvent.click(await screen.findByRole('button', { name: 'Scan for subtitles' }));
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledExactlyOnceWith('/api/v1/movies/{id}/subtitles/scan', {
				params: { path: { id: 1 } }
			})
		);
		await view.rerender({
			kind: 'movie',
			id: 2,
			files: [{ id: 2, relativePath: 'Other.mkv' }]
		});
		await screen.findByRole('button', { name: 'Scan for subtitles' });

		const scanned: MovieSubtitles = {
			languageProfileId: null,
			subtitles: [
				{
					id: 90,
					movieFileId: 1,
					episodeFileId: null,
					language: 'en',
					kind: 'normal',
					relativePath: 'Movie.en.srt',
					provider: 'opensubtitles',
					score: 80,
					addedAt
				}
			]
		};
		resolveScan({ data: scanned, error: undefined });
		await vi.waitFor(() =>
			expect(client.getQueryData(['movie', 1, 'subtitles'])).toEqual(scanned)
		);
		expect(client.getQueryData(['movie', 2, 'subtitles'])).toEqual(movieTwo);
		expect(screen.queryByRole('status')).toBeNull();
	});

	it('invalidates the title that started an in-flight download', async () => {
		signIn(['library:read', 'subtitles:manage']);
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/movies/{id}/subtitles') {
				return { data: movieSubtitles, error: undefined };
			}
			if (path === '/api/v1/language-profiles') {
				return { data: languageProfiles, error: undefined };
			}
			if (path === '/api/v1/movies/{id}/files/{fid}/subtitles/search') {
				return { data: [candidate], error: undefined };
			}
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		let resolveDownload!: (value: unknown) => void;
		post.mockImplementation(
			() =>
				new Promise((resolve) => {
					resolveDownload = resolve;
				}) as never
		);
		const client = new QueryClient();
		const invalidateQueries = vi.spyOn(client, 'invalidateQueries');
		const view = render(
			TitleSubtitles,
			{ kind: 'movie', id: 1, files: [{ id: 1, relativePath: 'Movie.mkv' }] },
			{ wrapper: QueryWrapper, wrapperProps: { client } }
		);

		await fireEvent.click(
			await screen.findByRole('button', { name: 'Search subtitles for Movie.mkv' })
		);
		expect(await screen.findByText('Pilot.S01E01.WEB-DL')).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Download Pilot.S01E01.WEB-DL' }));
		await vi.waitFor(() => expect(post).toHaveBeenCalledTimes(1));
		await view.rerender({
			kind: 'movie',
			id: 2,
			files: [{ id: 2, relativePath: 'Other.mkv' }]
		});

		resolveDownload({
			data: {
				id: 2,
				movieFileId: 1,
				episodeFileId: null,
				language: 'fr',
				kind: 'normal',
				relativePath: 'Movie.fr.srt',
				provider: 'opensubtitles',
				score: 92,
				addedAt
			},
			error: undefined
		});
		await vi.waitFor(() =>
			expect(invalidateQueries).toHaveBeenCalledWith({
				queryKey: ['movie', 1, 'subtitles']
			})
		);
		expect(invalidateQueries).not.toHaveBeenCalledWith({
			queryKey: ['movie', 2, 'subtitles']
		});
		expect(screen.queryByText('Downloaded Movie.fr.srt.')).toBeNull();
	});

	it('keeps the delete dialog open while deleting and clears its error on close', async () => {
		signIn(['library:read', 'subtitles:manage']);
		answerGets();
		let resolveDelete!: (value: unknown) => void;
		del.mockImplementation(
			() =>
				new Promise((resolve) => {
					resolveDelete = resolve;
				}) as never
		);

		render(TitleSubtitles, { kind: 'show', id: 7, files: showFiles }, { wrapper: QueryWrapper });
		await fireEvent.click(
			await screen.findByRole('button', { name: 'Delete subtitle Season 1/Pilot.en.srt' })
		);
		const dialog = await screen.findByRole('alertdialog');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Delete' }));
		await vi.waitFor(() => expect(del).toHaveBeenCalledTimes(1));
		await vi.waitFor(() =>
			expect(
				(within(dialog).getByRole('button', { name: 'Cancel' }) as HTMLButtonElement).disabled
			).toBe(true)
		);
		await fireEvent.keyDown(document.body, { key: 'Escape' });
		expect(screen.getByRole('alertdialog')).toBeTruthy();

		resolveDelete({
			data: undefined,
			error: { detail: 'The subtitle could not be deleted.' }
		});
		expect((await within(dialog).findByRole('alert')).textContent).toContain(
			'The subtitle could not be deleted.'
		);
		const cancel = within(dialog).getByRole('button', { name: 'Cancel' });
		await vi.waitFor(() => expect((cancel as HTMLButtonElement).disabled).toBe(false));
		await fireEvent.click(cancel);
		await vi.waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());

		await fireEvent.click(
			screen.getByRole('button', { name: 'Delete subtitle Season 1/Pilot.en.srt' })
		);
		const reopened = await screen.findByRole('alertdialog');
		expect(within(reopened).queryByRole('alert')).toBeNull();
	});
});
