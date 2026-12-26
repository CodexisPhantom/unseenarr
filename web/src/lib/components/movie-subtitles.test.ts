// @vitest-environment jsdom
import { cleanup, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import MovieSubtitles from '#lib/components/movie-subtitles.svelte';
import { session } from '#lib/session.svelte.js';
import type { MovieSubtitles as MovieSubtitlesResponse } from '#lib/subtitles.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const addedAt = '2026-12-05T23:30:00.000Z';
const subtitles: MovieSubtitlesResponse = {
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
		permissions: ['library:read'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('movie-subtitles', () => {
	it('shows when a subtitle was added in local time', async () => {
		get.mockImplementation((async (path: string) => ({
			data: path.includes('subtitles') ? subtitles : [],
			error: undefined
		})) as never);

		render(
			MovieSubtitles,
			{ movieId: 1, files: [{ id: 1, relativePath: 'Movie.mkv' }] },
			{ wrapper: QueryWrapper }
		);

		expect(await screen.findByText(new Date(addedAt).toLocaleString())).toBeTruthy();
	});
});
