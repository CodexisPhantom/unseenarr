// @vitest-environment jsdom
import { QueryClient } from '@tanstack/svelte-query';
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import IndexerBulkEditDialog from '#lib/components/indexer-bulk-edit-dialog.svelte';
import type { Proxy } from '#lib/proxy.js';
import type { Tag } from '#lib/tags.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn() }
}));

const post = vi.mocked(api.POST);

const tags: Tag[] = [
	{ id: 1, label: '4k' },
	{ id: 2, label: 'hd' }
];

const proxy: Proxy = {
	id: 4,
	name: 'Work',
	address: 'socks5h://proxy.example:1080',
	hasCredentials: false,
	urlMustBeReentered: false,
	urlInvalid: false,
	bypassLocal: true,
	indexerCount: 1,
	overridden: []
};

async function chooseSelect(trigger: HTMLElement, label: string) {
	await fireEvent.pointerDown(trigger, { button: 0, pointerType: 'mouse' });
	const option = await screen.findByRole('option', { name: label });
	await fireEvent.pointerDown(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
	await fireEvent.pointerUp(option, { pointerType: 'mouse', clientX: 0, clientY: 0 });
	await vi.waitFor(() => expect(screen.queryByRole('option', { name: label })).toBeNull());
}

beforeEach(async () => {
	await setup();
	post.mockResolvedValue({ data: [], error: undefined } as never);
});

afterEach(() => {
	cleanup();
	vi.clearAllMocks();
});

describe('indexer-bulk-edit-dialog', () => {
	it('sends every chosen field and leaves untouched fields out', async () => {
		const onsaved = vi.fn();
		render(
			IndexerBulkEditDialog,
			{ props: { open: true, ids: [3, 4], tags, proxies: [proxy], onsaved } },
			{ wrapper: QueryWrapper }
		);

		await chooseSelect(screen.getByRole('combobox', { name: 'Enabled' }), 'Disabled');
		await fireEvent.input(screen.getByLabelText('Priority'), { target: { value: '5' } });
		await chooseSelect(screen.getByRole('combobox', { name: 'Proxy' }), 'Work');
		await chooseSelect(screen.getByRole('combobox', { name: 'RSS sync' }), 'Off');
		await chooseSelect(screen.getByRole('combobox', { name: 'Automatic search' }), 'Off');
		await chooseSelect(screen.getByRole('combobox', { name: 'Interactive search' }), 'Off');
		// Each tag appears under both Add tags and Remove tags.
		await fireEvent.click(screen.getAllByRole('checkbox', { name: '4k' })[0]);
		await fireEvent.click(screen.getAllByRole('checkbox', { name: 'hd' })[1]);

		await fireEvent.click(screen.getByRole('button', { name: 'Apply to 2 indexers' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/indexers/bulk-edit', {
				body: {
					ids: [3, 4],
					enabled: false,
					priority: 5,
					proxyId: 4,
					enableRss: false,
					enableAutomaticSearch: false,
					enableInteractiveSearch: false,
					addTags: [1],
					removeTags: [2]
				}
			})
		);
		await vi.waitFor(() => expect(onsaved).toHaveBeenCalled());
	});

	it('does not change fields left empty in the form', async () => {
		render(
			IndexerBulkEditDialog,
			{ props: { open: true, ids: [5], tags: [], proxies: [proxy] } },
			{ wrapper: QueryWrapper }
		);

		const priority = screen.getByLabelText('Priority') as HTMLInputElement;
		const apply = screen.getByRole('button', {
			name: 'Apply to 1 indexer'
		}) as HTMLButtonElement;
		expect(priority.value).toBe('');
		expect(apply.disabled).toBe(true);

		await fireEvent.input(priority, { target: { value: '7' } });
		await fireEvent.click(apply);
		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/indexers/bulk-edit', {
				body: { ids: [5], priority: 7 }
			})
		);
	});

	it('clears a proxy only when No proxy is chosen', async () => {
		render(
			IndexerBulkEditDialog,
			{ props: { open: true, ids: [5], tags: [], proxies: [proxy] } },
			{ wrapper: QueryWrapper }
		);

		const priority = screen.getByLabelText('Priority') as HTMLInputElement;
		await fireEvent.input(priority, { target: { value: '8' } });
		await fireEvent.input(priority, { target: { value: '' } });
		expect(
			(screen.getByRole('button', { name: 'Apply to 1 indexer' }) as HTMLButtonElement).disabled
		).toBe(true);
		await chooseSelect(screen.getByRole('combobox', { name: 'Proxy' }), 'No proxy');
		await fireEvent.click(screen.getByRole('button', { name: 'Apply to 1 indexer' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/indexers/bulk-edit', {
				body: { ids: [5], proxyId: null }
			})
		);
	});

	it('invalidates the indexer list and statistics after saving', async () => {
		const client = new QueryClient();
		client.setQueryData(['indexers'], []);
		client.setQueryData(['indexer-statistics'], {});
		render(
			IndexerBulkEditDialog,
			{ props: { open: true, ids: [5], tags: [], proxies: [] } },
			{ wrapper: QueryWrapper, wrapperProps: { client } }
		);
		await fireEvent.input(screen.getByLabelText('Priority'), { target: { value: '7' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Apply to 1 indexer' }));
		await vi.waitFor(() =>
			expect(client.getQueryState(['indexer-statistics'])?.isInvalidated).toBe(true)
		);
		expect(client.getQueryState(['indexers'])?.isInvalidated).toBe(true);
	});

	it('refuses a priority outside 1 to 50', async () => {
		render(
			IndexerBulkEditDialog,
			{ props: { open: true, ids: [5], tags: [], proxies: [] } },
			{ wrapper: QueryWrapper }
		);

		await fireEvent.input(screen.getByLabelText('Priority'), { target: { value: '0' } });
		expect(await screen.findByText('Priority is a whole number from 1 to 50.')).toBeTruthy();
		expect(
			(screen.getByRole('button', { name: 'Apply to 1 indexer' }) as HTMLButtonElement).disabled
		).toBe(true);
	});

	it('uses singular copy for one indexer', async () => {
		render(
			IndexerBulkEditDialog,
			{ props: { open: true, ids: [5], tags: [], proxies: [] } },
			{ wrapper: QueryWrapper }
		);
		expect(await screen.findByText('Edit 1 indexer')).toBeTruthy();
	});

	it('shows tag and select errors on their fields and resets on reopen', async () => {
		post.mockResolvedValue({
			data: undefined,
			error: {
				title: 'Validation failed',
				status: 422,
				code: 'validation',
				errors: [
					{ field: 'addTags', message: 'must be ids of existing tags' },
					{ field: 'removeTags', message: 'must be ids of existing tags' },
					{ field: 'enabled', message: 'must be true or false' }
				]
			}
		} as never);
		const { rerender } = render(
			IndexerBulkEditDialog,
			{ props: { open: true, ids: [3], tags, proxies: [proxy] } },
			{ wrapper: QueryWrapper }
		);
		await chooseSelect(screen.getByRole('combobox', { name: 'Enabled' }), 'Disabled');
		await fireEvent.click(screen.getAllByRole('checkbox', { name: '4k' })[0]);
		await fireEvent.click(screen.getAllByRole('checkbox', { name: 'hd' })[1]);
		await fireEvent.click(screen.getByRole('button', { name: 'Apply to 1 indexer' }));

		await vi.waitFor(() =>
			expect(screen.getAllByText('must be ids of existing tags')).toHaveLength(2)
		);
		expect(screen.getByText('must be true or false')).toBeTruthy();
		expect(screen.getByRole('combobox', { name: 'Enabled' }).getAttribute('aria-invalid')).toBe(
			'true'
		);

		await rerender({ open: false, ids: [3], tags, proxies: [proxy] });
		await rerender({ open: true, ids: [3], tags, proxies: [proxy] });
		await vi.waitFor(() =>
			expect(screen.queryByText('must be true or false')).toBeNull()
		);
		expect((screen.getByLabelText('Priority') as HTMLInputElement).value).toBe('');
	});
});
