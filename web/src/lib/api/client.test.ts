import { afterEach, describe, expect, it, vi } from 'vite-plus/test';
import { api, skipAuthRedirect } from './client.js';

function stubBrowser(href: string, base?: string) {
	const assign = vi.fn();
	vi.stubGlobal('window', { location: { href, assign } });
	vi.stubGlobal('document', {
		querySelector: () => (base ? { getAttribute: () => base } : null)
	});
	return assign;
}

function unauthorizedFetch() {
	return vi.fn(
		async () =>
			new Response(JSON.stringify({ detail: 'Signed out.' }), {
				status: 401,
				headers: { 'content-type': 'application/json' }
			})
	) as unknown as (input: Request) => Promise<Response>;
}

afterEach(() => {
	vi.unstubAllGlobals();
});

describe('api client 401 redirect', () => {
	it('redirects other requests with the current page and the base path', async () => {
		const assign = stubBrowser('http://localhost/unseenarr/library?sort=title', '/unseenarr');
		await api.GET('/api/v1/setup', {
			baseUrl: 'http://localhost',
			fetch: unauthorizedFetch()
		});
		expect(assign).toHaveBeenCalledWith('/unseenarr/login?redirectTo=%2Flibrary%3Fsort%3Dtitle');
	});

	it('lets the layout own its /me probe redirect', async () => {
		const assign = stubBrowser('http://localhost/unseenarr/old-page', '/unseenarr');
		await api.GET('/api/v1/me', {
			baseUrl: 'http://localhost',
			fetch: unauthorizedFetch(),
			...skipAuthRedirect
		});
		expect(assign).not.toHaveBeenCalled();
	});

	it('keeps the redirect for a /me 401 from another caller', async () => {
		const assign = stubBrowser('http://localhost/unseenarr/library', '/unseenarr');
		await api.GET('/api/v1/me', {
			baseUrl: 'http://localhost',
			fetch: unauthorizedFetch()
		});
		expect(assign).toHaveBeenCalledWith('/unseenarr/login?redirectTo=%2Flibrary');
	});
});
