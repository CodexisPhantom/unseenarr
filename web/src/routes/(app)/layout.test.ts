// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vite-plus/test';
import { api, skipAuthRedirect } from '#lib/api/client.js';
import { load } from './+layout';

vi.mock('$app/paths', () => ({
	resolve: (path: string) => (path.startsWith('/') ? path : `/${path}`)
}));
vi.mock('#lib/api/client.js', () => ({
	api: { GET: vi.fn() },
	skipAuthRedirect: { skipAuthRedirect: true }
}));

const get = vi.mocked(api.GET);

function setBase(value: string) {
	document.head.querySelector('meta[name="unseenarr-base"]')?.remove();
	if (!value) return;
	const meta = document.createElement('meta');
	meta.setAttribute('name', 'unseenarr-base');
	meta.setAttribute('content', value);
	document.head.append(meta);
}

afterEach(() => {
	document.head.querySelector('meta[name="unseenarr-base"]')?.remove();
	vi.clearAllMocks();
});

function mockUnauthorizedMe() {
	get.mockImplementation(async (path: string) => {
		if (path === '/api/v1/setup') {
			return {
				data: { required: false },
				response: new Response(null, { status: 200 })
			} as never;
		}
		if (path === '/api/v1/me') {
			return {
				data: undefined,
				response: new Response(null, { status: 401 })
			} as never;
		}
		throw new Error(`Unexpected GET ${path}`);
	});
}

async function redirectFrom(url: URL) {
	mockUnauthorizedMe();
	try {
		await load({ url } as never);
	} catch (thrown) {
		return thrown as { status: number; location: string };
	}
	throw new Error('The layout did not redirect.');
}

describe('(app) layout 401 redirect', () => {
	it('keeps the requested page under a base path and skips the API middleware redirect', async () => {
		setBase('/unseenarr');
		const redirect = await redirectFrom(
			new URL('https://example.test/unseenarr/library?sort=title')
		);
		expect(redirect.status).toBe(307);
		expect(redirect.location).toBe('/unseenarr/login?redirectTo=%2Flibrary%3Fsort%3Dtitle');
		expect(get).toHaveBeenCalledWith('/api/v1/me', skipAuthRedirect);
	});

	it('keeps the requested page on a root install', async () => {
		const redirect = await redirectFrom(new URL('https://example.test/library?sort=title'));
		expect(redirect.status).toBe(307);
		expect(redirect.location).toBe('/login?redirectTo=%2Flibrary%3Fsort%3Dtitle');
	});
});
