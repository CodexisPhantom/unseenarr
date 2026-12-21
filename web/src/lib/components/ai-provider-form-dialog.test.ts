// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import AiProviderFormDialog from '#lib/components/ai-provider-form-dialog.svelte';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import type { AiProvider } from '#lib/ai.js';

vi.mock('#lib/api/client.js', () => ({
	api: { POST: vi.fn(), PATCH: vi.fn() }
}));

const patch = vi.mocked(api.PATCH);

afterEach(cleanup);
beforeEach(async () => {
	await setup();
	vi.clearAllMocks();
});

const provider: AiProvider = {
	id: 4,
	name: 'Local',
	kind: 'openai_compatible',
	url: 'https://api.openai.example/v1',
	model: 'gpt-test',
	hasApiKey: true,
	apiKeyMustBeReentered: false,
	enabled: true,
	createdAt: '2026-12-20T12:00:00.000Z'
};

async function renderDialog(value: AiProvider | null) {
	render(AiProviderFormDialog, { props: { open: true, provider: value } }, { wrapper: QueryWrapper });
	await screen.findByLabelText('Name');
	return document.querySelector('form');
}

describe('ai-provider-form-dialog', () => {
	it('offers to remove the stored key when the provider has one', async () => {
		await renderDialog(provider);
		expect(screen.getByLabelText('Remove the stored API key')).toBeTruthy();
	});

	it('offers to remove the key when it must be re-entered even if hasApiKey is false', async () => {
		await renderDialog({ ...provider, hasApiKey: false, apiKeyMustBeReentered: true });
		expect(screen.getByText('The stored API key cannot be read. Enter it again.')).toBeTruthy();
		expect(screen.getByLabelText('Remove the stored API key')).toBeTruthy();
	});

	it('hides the removal checkbox for a new provider or one without a key', async () => {
		await renderDialog(null);
		expect(screen.queryByLabelText('Remove the stored API key')).toBeNull();
		cleanup();
		await renderDialog({ ...provider, hasApiKey: false });
		expect(screen.queryByLabelText('Remove the stored API key')).toBeNull();
	});

	it('sends an empty key when the stored key is removed', async () => {
		patch.mockResolvedValue({ data: provider } as never);
		const form = await renderDialog(provider);
		if (!form) throw new Error('The provider form did not render.');
		await fireEvent.click(screen.getByLabelText('Remove the stored API key'));
		await fireEvent.submit(form);

		await vi.waitFor(() =>
			expect(patch).toHaveBeenCalledWith('/api/v1/ai/providers/{id}', {
				params: { path: { id: 4 } },
				body: {
					name: 'Local',
					url: 'https://api.openai.example/v1',
					model: 'gpt-test',
					enabled: true,
					apiKey: ''
				}
			})
		);
	});
});
