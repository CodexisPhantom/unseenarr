// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, setup } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vite-plus/test';
import { api } from '#lib/api/client.js';
import AiLimitsSection from '#lib/components/ai-limits-section.svelte';
import type { AiSettings } from '#lib/settings-forms.js';
import { session } from '#lib/session.svelte.js';
import QueryWrapper from '#lib/test-utils/query-wrapper.svelte';

vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn(), PUT: vi.fn() }
}));

const get = vi.mocked(api.GET);
const put = vi.mocked(api.PUT);

const settings: AiSettings = {
	dailyTokenCap: 1_000_000,
	providerTimeoutSeconds: 60,
	maxToolIterations: 8,
	maxToolCallsPerTurn: 16,
	maxTokensPerTurn: 100_000,
	overridden: []
};

afterEach(() => {
	cleanup();
	session.me = null;
	vi.clearAllMocks();
});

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
		permissions: ['settings:read', 'settings:manage'],
		scopedPermissions: []
	};
});

async function renderWith(current: AiSettings = settings) {
	let saved = { ...current };
	get.mockImplementation(async () => ({ data: saved, error: undefined }) as never);
	put.mockImplementation(async (_path: string, options: { body: Partial<AiSettings> }) => {
		saved = { ...saved, ...options.body };
		return { data: saved, error: undefined } as never;
	});
	const result = render(AiLimitsSection, {}, { wrapper: QueryWrapper });
	await screen.findByLabelText('Daily token cap');
	return result;
}

function formOf() {
	const form = screen.getByRole('button', { name: 'Save' }).closest('form');
	if (!form) throw new Error('The AI limits form did not render.');
	return form;
}

describe('AiLimitsSection', () => {
	it('shows every limit and saves only the changed field', async () => {
		await renderWith();
		expect(get).toHaveBeenCalledWith('/api/v1/settings/ai');
		expect((screen.getByLabelText('Daily token cap') as HTMLInputElement).value).toBe('1000000');
		expect((screen.getByLabelText('Provider timeout, in seconds') as HTMLInputElement).value).toBe(
			'60'
		);
		expect((screen.getByLabelText('Tool iterations per turn') as HTMLInputElement).value).toBe('8');
		expect((screen.getByLabelText('Tool calls per turn') as HTMLInputElement).value).toBe('16');
		expect((screen.getByLabelText('Tokens per turn') as HTMLInputElement).value).toBe('100000');

		await fireEvent.input(screen.getByLabelText('Daily token cap'), {
			target: { value: '500000' }
		});
		await fireEvent.submit(formOf());

		await vi.waitFor(() =>
			expect(put).toHaveBeenCalledWith('/api/v1/settings/ai', {
				body: { dailyTokenCap: 500000 }
			})
		);
	});

	it('disables a field set by the environment and marks it', async () => {
		await renderWith({ ...settings, overridden: ['providerTimeoutSeconds'] });

		const input = screen.getByLabelText('Provider timeout, in seconds') as HTMLInputElement;
		expect(input.disabled).toBe(true);
		expect(screen.getByText('Set by an environment variable')).toBeTruthy();
	});

	it('blocks Save and shows an error while a number input is empty', async () => {
		await renderWith();
		await fireEvent.input(screen.getByLabelText('Daily token cap'), {
			target: { value: '500000' }
		});
		await fireEvent.input(screen.getByLabelText('Provider timeout, in seconds'), {
			target: { value: '' }
		});

		expect((screen.getByRole('button', { name: 'Save' }) as HTMLButtonElement).disabled).toBe(
			true
		);
		expect(await screen.findByText('Enter a number.')).toBeTruthy();
		await fireEvent.submit(formOf());
		expect(put).not.toHaveBeenCalled();
	});

	it('keeps edits made while a save is in flight', async () => {
		await renderWith();
		const daily = screen.getByLabelText('Daily token cap') as HTMLInputElement;
		const timeout = screen.getByLabelText('Provider timeout, in seconds') as HTMLInputElement;
		let resolvePut!: (value: unknown) => void;
		put.mockImplementation(
			() =>
				new Promise((resolve) => {
					resolvePut = resolve;
				}) as never
		);

		await fireEvent.input(daily, { target: { value: '500000' } });
		await fireEvent.submit(formOf());
		await vi.waitFor(() => expect(put).toHaveBeenCalled());

		await fireEvent.input(timeout, { target: { value: '30' } });
		resolvePut({ data: { ...settings, dailyTokenCap: 500000 }, error: undefined });
		await vi.waitFor(() => expect(daily.value).toBe('500000'));
		expect(timeout.value).toBe('30');
	});

	it('shows an alert and refetches when the environment overrides a setting', async () => {
		await renderWith();
		put.mockResolvedValue({
			data: undefined,
			error: {
				type: 'https://unseenarr.invalid/problems/setting_overridden',
				title: 'The environment sets this setting',
				status: 409,
				code: 'setting_overridden',
				detail: 'Change UNSEENARR_SETTING_AI_DAILY_TOKEN_CAP in the environment instead.'
			}
		} as never);

		await fireEvent.input(screen.getByLabelText('Daily token cap'), {
			target: { value: '500000' }
		});
		await fireEvent.submit(formOf());

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toBe(
			'Change UNSEENARR_SETTING_AI_DAILY_TOKEN_CAP in the environment instead.'
		);
		await vi.waitFor(() => expect(get).toHaveBeenCalledTimes(2));
	});

	it('shows a server field error next to the input', async () => {
		await renderWith();
		put.mockResolvedValue({
			data: undefined,
			error: {
				title: 'Validation failed',
				status: 422,
				detail: 'Validation failed',
				errors: [{ field: 'dailyTokenCap', message: 'must be between 0 and 100000000' }]
			}
		} as never);

		await fireEvent.input(screen.getByLabelText('Daily token cap'), {
			target: { value: '200000000' }
		});
		await fireEvent.submit(formOf());

		expect(await screen.findByText('must be between 0 and 100000000')).toBeTruthy();
	});

	it('hides Save without settings:manage', async () => {
		session.me = { ...session.me!, permissions: ['settings:read'] };
		await renderWith();

		expect(screen.queryByRole('button', { name: 'Save' })).toBeNull();
		expect((screen.getByLabelText('Daily token cap') as HTMLInputElement).disabled).toBe(true);
	});

	it('shows the load error', async () => {
		get.mockResolvedValue({
			data: undefined,
			error: { detail: 'The AI limits could not be loaded.' }
		} as never);
		render(AiLimitsSection, {}, { wrapper: QueryWrapper });

		expect(await screen.findByText('The AI limits could not be loaded.')).toBeTruthy();
	});
});
