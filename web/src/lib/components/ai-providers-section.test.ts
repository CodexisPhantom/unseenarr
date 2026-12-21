// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import AiProvidersSection from '#lib/components/ai-providers-section.svelte';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';
import type { AiProvider } from '#lib/ai.js';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), POST: vi.fn(), DELETE: vi.fn() }
}));

const get = vi.mocked(api.GET);
const post = vi.mocked(api.POST);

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

async function renderSection() {
	get.mockResolvedValue({ data: [provider], error: undefined } as never);
	render(AiProvidersSection, {}, { wrapper: QueryWrapper });
	await screen.findByText('Local');
}

describe('ai-providers-section', () => {
	it('tests a provider and shows the endpoint answer', async () => {
		post.mockResolvedValue({
			data: { ok: true, message: 'gpt-test answered.' },
			error: undefined
		} as never);
		await renderSection();
		await fireEvent.click(screen.getByRole('button', { name: 'Test' }));

		await vi.waitFor(() =>
			expect(post).toHaveBeenCalledWith('/api/v1/ai/providers/{id}/test', {
				params: { path: { id: 4 } }
			})
		);
		expect(await screen.findByText('gpt-test answered.')).toBeTruthy();
	});

	it('shows the problem detail when the test endpoint refuses the provider', async () => {
		post.mockResolvedValue({
			data: undefined,
			error: { detail: 'The endpoint refused the key.' }
		} as never);
		await renderSection();
		await fireEvent.click(screen.getByRole('button', { name: 'Test' }));

		expect(await screen.findByText('The endpoint refused the key.')).toBeTruthy();
	});

	it('surfaces a thrown test error through onError', async () => {
		post.mockRejectedValue(new Error('Network unavailable'));
		await renderSection();
		await fireEvent.click(screen.getByRole('button', { name: 'Test' }));

		expect(await screen.findByText('Network unavailable')).toBeTruthy();
	});
});
