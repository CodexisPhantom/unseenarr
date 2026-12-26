// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import ProfilesPage from './+page.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), PATCH: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);

const movieFormat = { id: 1, name: 'HDR', mediaKind: 'movie' };
const showFormat = { id: 2, name: 'x265', mediaKind: 'show' };

const profile = {
	id: 1,
	name: 'HD',
	mediaKind: 'movie',
	language: 'any',
	cutoff: 7,
	upgradeAllowed: true,
	minFormatScore: 0,
	cutoffFormatScore: 0,
	minUpgradeFormatScore: 1,
	items: [{ type: 'quality', qualityId: 7, allowed: true }],
	protocolPreference: null,
	formatScores: [{ customFormatId: 1, name: 'HDR', score: 300 }]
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
		permissions: ['profiles:read', 'profiles:manage'],
		scopedPermissions: []
	};
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

function mockGet(profiles: unknown[], formats: unknown[]) {
	get.mockImplementation((async (path: string) => {
		if (path === '/api/v1/quality-profiles') return { data: profiles, error: undefined };
		if (path === '/api/v1/custom-formats') return { data: formats, error: undefined };
		throw new Error(`Unexpected GET ${path}`);
	}) as never);
}

function deferred<T>() {
	let resolve!: (value: T) => void;
	const promise = new Promise<T>((fulfil) => {
		resolve = fulfil;
	});
	return { promise, resolve };
}

async function openNewProfile() {
	render(ProfilesPage, {}, { wrapper: QueryWrapper });
	await fireEvent.click(await screen.findByRole('button', { name: 'New profile' }));
}

async function chooseKind(label: string) {
	const trigger = screen.getByRole('combobox', { name: 'For' });
	await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
	const option = await screen.findByRole('option', { name: label });
	await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
	await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
}

describe('profiles page', () => {
	it('lists movie formats when no profile exists yet', async () => {
		mockGet([], [movieFormat, showFormat]);
		await openNewProfile();

		const input = (await screen.findByLabelText('HDR')) as HTMLInputElement;
		expect(input.value).toBe('0');
		expect(screen.queryByLabelText('x265')).toBeNull();
	});

	it('keeps typed input when custom formats resolve after opening a new profile', async () => {
		const formats = deferred<{ data: unknown[]; error: undefined }>();
		get.mockImplementation((async (path: string) => {
			if (path === '/api/v1/quality-profiles') return { data: [], error: undefined };
			if (path === '/api/v1/custom-formats') return await formats.promise;
			throw new Error(`Unexpected GET ${path}`);
		}) as never);
		render(ProfilesPage, {}, { wrapper: QueryWrapper });
		await fireEvent.click(await screen.findByRole('button', { name: 'New profile' }));
		const name = (await screen.findByLabelText('Name')) as HTMLInputElement;
		await fireEvent.input(name, { target: { value: 'My Profile' } });

		formats.resolve({ data: [movieFormat, showFormat], error: undefined });

		expect(await screen.findByLabelText('HDR')).toBeTruthy();
		expect((screen.getByLabelText('Name') as HTMLInputElement).value).toBe('My Profile');
	});

	it('changes the format rows when a new profile switches kind', async () => {
		mockGet([profile], [movieFormat, showFormat]);
		await openNewProfile();
		await screen.findByLabelText('HDR');

		await chooseKind('TV shows');

		expect(await screen.findByLabelText('x265')).toBeTruthy();
		await vi.waitFor(() => expect(screen.queryByLabelText('HDR')).toBeNull());
	});

	it('keeps an existing profile format scores when editing', async () => {
		mockGet([profile], [movieFormat, showFormat]);
		render(ProfilesPage, {}, { wrapper: QueryWrapper });

		await fireEvent.click(await screen.findByRole('button', { name: 'Edit' }));

		const input = (await screen.findByLabelText('HDR')) as HTMLInputElement;
		expect(input.value).toBe('300');
	});
});
