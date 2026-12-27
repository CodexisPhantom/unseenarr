// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import ShowAddDialog from '#lib/components/show-add-dialog.svelte';
import { session, type Me, type Permission } from '#lib/session.svelte.js';
import type { Show, ShowLookup } from '#lib/shows.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn() }
}));

const post = vi.mocked(api.POST);

const result: ShowLookup = {
	tmdbId: 1001,
	tvdbId: 3001,
	title: 'Test Show',
	originalTitle: 'Test Show',
	overview: '',
	year: 2020,
	posterPath: null,
	status: 'continuing'
};

const rootFolders = [{ id: 1, path: '/tv', libraryId: 10, accessible: true }];

const added = { id: 7, title: 'Test Show' } as Show;

function signIn(
	permissions: Permission[],
	scopedPermissions: Me['scopedPermissions'] = permissions.map((permission) => ({
		permission,
		libraryIds: null
	}))
) {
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
		scopedPermissions
	};
}

async function renderDialog() {
	const onadded = vi.fn();
	render(
		ShowAddDialog,
		{
			props: {
				open: true,
				result,
				rootFolders,
				profiles: [{ id: 2, name: 'Any' }],
				tags: [],
				onadded
			}
		},
		{ wrapper: QueryWrapper }
	);
	await screen.findByRole('button', { name: 'Add show' });
	const form = document.querySelector('form');
	if (!form) throw new Error('The add-show form did not render.');
	return { form, onadded };
}

beforeEach(async () => {
	await setup();
	post.mockResolvedValue({ data: added, error: undefined } as never);
});

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

describe('show-add-dialog', () => {
	it('sends searchOnAdd when the user asks for a search and may run it', async () => {
		signIn(['library:add', 'search:run']);
		const { form, onadded } = await renderDialog();

		const toggle = await screen.findByRole('switch', { name: 'Search when added' });
		expect(toggle.getAttribute('aria-checked')).toBe('false');
		await fireEvent.click(toggle);
		expect(toggle.getAttribute('aria-checked')).toBe('true');
		await fireEvent.submit(form);

		await vi.waitFor(() => expect(onadded).toHaveBeenCalledWith(added));
		expect(post).toHaveBeenCalledWith('/api/v1/shows', {
			body: expect.objectContaining({
				rootFolderId: 1,
				monitored: true,
				searchOnAdd: true
			})
		});
	});

	it('hides the switch and sends searchOnAdd false without search:run in the library', async () => {
		signIn(['library:add', 'search:run'], [{ permission: 'search:run', libraryIds: [99] }]);
		const { form } = await renderDialog();
		await screen.findByRole('switch', { name: 'Monitored' });

		expect(screen.queryByRole('switch', { name: 'Search when added' })).toBeNull();
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/shows', {
				body: expect.objectContaining({ searchOnAdd: false })
			})
		);
	});

	it('disables and unchecks the switch, links the hint and sends searchOnAdd false for an unmonitored show', async () => {
		signIn(['library:add', 'search:run']);
		const { form } = await renderDialog();

		const toggle = (await screen.findByRole(
			'switch',
			{ name: 'Search when added' }
		)) as HTMLButtonElement;
		await fireEvent.click(toggle);
		expect(toggle.getAttribute('aria-checked')).toBe('true');
		await fireEvent.click(screen.getByRole('switch', { name: 'Monitored' }));
		expect(toggle.disabled).toBe(true);
		expect(toggle.getAttribute('aria-checked')).toBe('false');
		const hint = screen.getByText('Search on add needs a monitored show.');
		expect(toggle.getAttribute('aria-describedby')).toBe(hint.id);
		await fireEvent.click(toggle);
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/shows', {
				body: expect.objectContaining({ monitored: false, searchOnAdd: false })
			})
		);
	});
});
