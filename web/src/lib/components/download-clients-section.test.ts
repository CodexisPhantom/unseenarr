// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import DownloadClientsSection from '#lib/components/download-clients-section.svelte';
import type { DownloadClient } from '#lib/download-clients.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

const client: DownloadClient = {
	id: 1,
	name: 'Home qBit',
	kind: 'qbittorrent',
	url: 'http://qbittorrent:8080',
	username: 'admin',
	hasPassword: true,
	passwordMustBeReentered: false,
	hasApiKey: false,
	apiKeyMustBeReentered: false,
	category: 'movies',
	remotePath: null,
	localPath: null,
	enabled: true,
	removeCompleted: false,
	priority: 10,
	unhealthy: false,
	tags: [],
	createdAt: '2026-11-25T00:00:00.000Z'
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
		permissions: ['clients:manage'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('download-clients-section', () => {
	it('shows a message when the test request fails', async () => {
		get.mockResolvedValue({ data: [client], error: undefined } as never);
		post.mockRejectedValue(new Error('Network unavailable'));
		render(DownloadClientsSection, {}, { wrapper: QueryWrapper });
		await screen.findByText('Home qBit');

		await fireEvent.click(screen.getByRole('button', { name: 'Test' }));

		expect(await screen.findByText('Network unavailable')).toBeTruthy();
		expect(screen.getByRole('status').textContent).toContain('Network unavailable');
	});
});
