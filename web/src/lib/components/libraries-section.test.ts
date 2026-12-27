// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import LibrariesSection from '#lib/components/libraries-section.svelte';
import type { components } from '#lib/api/schema.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), PATCH: vi.fn(), DELETE: vi.fn(), PUT: vi.fn() }
}));

const get = vi.mocked(api.GET);

type Library = components['schemas']['Library'];
type LibraryRequestLimits = components['schemas']['LibraryRequestLimits'];

function library(id: number, name: string): Library {
	return {
		id,
		name,
		rootFolderIds: [],
		createdAt: '2026-01-01T00:00:00.000Z',
		updatedAt: '2026-01-01T00:00:00.000Z'
	};
}

const limits: LibraryRequestLimits = {
	maxOpenPerUser: null,
	expiryDays: null,
	globalMaxOpenPerUser: 20,
	globalExpiryDays: 7,
	effectiveMaxOpenPerUser: 20,
	effectiveExpiryDays: 7
};

const libraries = [library(1, 'Movies'), library(2, 'Kids')];

function signedIn(manageIn: number[]) {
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
		permissions: ['settings:read', 'settings:manage'],
		scopedPermissions: [
			{ permission: 'settings:read', libraryIds: null },
			{ permission: 'settings:manage', libraryIds: manageIn }
		]
	};
}

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

beforeEach(async () => {
	await setup();
	signedIn([1, 2]);
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/libraries') return { data: libraries, error: undefined };
		if (path === '/api/v1/libraries/{id}/request-limits') return { data: limits, error: undefined };
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
});

describe('LibrariesSection', () => {
	it('opens the request limits dialog for a library', async () => {
		render(LibrariesSection, {}, { wrapper: QueryWrapper });
		const buttons = await screen.findAllByRole('button', { name: 'Request limits' });
		expect(buttons.length).toBe(2);

		await fireEvent.click(buttons[0]);
		expect(await screen.findByText('Request limits for Movies')).toBeTruthy();
		expect(await screen.findByLabelText('Open requests per user')).toBeTruthy();
	});

	it('shows request limits only where the caller can manage the library', async () => {
		signedIn([1]);
		render(LibrariesSection, {}, { wrapper: QueryWrapper });
		expect(await screen.findAllByRole('button', { name: 'Request limits' })).toHaveLength(1);
	});
});
