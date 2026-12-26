// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import DownloadClientFormDialog from '#lib/components/download-client-form-dialog.svelte';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn(), PATCH: vi.fn() }
}));

const post = vi.mocked(api.POST);

beforeEach(async () => {
	await setup();
});

afterEach(() => {
	cleanup();
	vi.clearAllMocks();
});

describe('download-client-form-dialog', () => {
	it('types, changes and empties priority and disables Save with an alert', async () => {
		post.mockResolvedValue({ data: {}, error: undefined } as never);
		render(
			DownloadClientFormDialog,
			{ props: { open: true, client: null } },
			{ wrapper: QueryWrapper }
		);
		await screen.findByLabelText('Name');

		await fireEvent.input(screen.getByLabelText('Name'), { target: { value: 'qBit' } });
		await fireEvent.input(screen.getByLabelText('Address'), {
			target: { value: 'http://qbittorrent:8080' }
		});
		const priority = screen.getByLabelText('Priority') as HTMLInputElement;
		const save = screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement;
		expect(priority.value).toBe('25');
		expect(save.disabled).toBe(false);

		await fireEvent.input(priority, { target: { value: '10' } });
		expect(priority.value).toBe('10');
		await fireEvent.input(priority, { target: { value: '20' } });
		expect(priority.value).toBe('20');
		expect(save.disabled).toBe(false);

		await fireEvent.input(priority, { target: { value: '' } });
		expect(priority.value).toBe('');
		expect(save.disabled).toBe(true);
		expect((await screen.findByRole('alert')).textContent).toContain('Priority');

		await fireEvent.input(priority, { target: { value: '20' } });
		expect(save.disabled).toBe(false);
		await fireEvent.click(save);

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith(
				'/api/v1/download-clients',
				expect.objectContaining({
					body: expect.objectContaining({ name: 'qBit', priority: 20 })
				})
			)
		);
	});
});
