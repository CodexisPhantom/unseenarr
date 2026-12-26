// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import type { SubtitleSettings } from '#lib/subtitles.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import SubtitlesPage from './+page.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), PUT: vi.fn() }
}));

const get = vi.mocked(api.GET);
const put = vi.mocked(api.PUT);

const settings: SubtitleSettings = {
	defaultProfileId: null,
	minimumScore: 60,
	excludeMachineTranslated: true,
	hasApiKey: false,
	apiKeyMustBeReentered: false,
	hasCredentials: false,
	overridden: []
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
		isOwner: false,
		permissions: ['library:read', 'subtitles:manage'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('SubtitlesPage', () => {
	it('types, changes and empties the minimum score', async () => {
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/settings/subtitles') return { data: settings, error: undefined };
			if (path === '/api/v1/language-profiles') return { data: [], error: undefined };
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		put.mockResolvedValue({ data: settings, error: undefined } as never);
		render(SubtitlesPage, {}, { wrapper: QueryWrapper });

		const score = (await screen.findByLabelText('Minimum score')) as HTMLInputElement;
		expect(score.value).toBe('60');
		const save = screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement;

		await fireEvent.input(score, { target: { value: '80' } });
		expect(save.disabled).toBe(false);
		await fireEvent.click(save);
		await vi.waitFor(() =>
			expect(put).toHaveBeenLastCalledWith('/api/v1/settings/subtitles', {
				body: { minimumScore: 80 }
			})
		);

		await fireEvent.input(score, { target: { value: '90' } });
		expect(save.disabled).toBe(false);
		await fireEvent.input(score, { target: { value: '' } });

		expect(score.value).toBe('');
		expect(save.disabled).toBe(true);
		expect((await screen.findByRole('alert')).textContent).toContain('Minimum score');
	});
});
