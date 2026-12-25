import { describe, expect, it } from 'vite-plus/test';
import { loginRedirectFor, safeRedirect, signInMessage } from './auth.js';

describe('signInMessage', () => {
	it('uses one message for a wrong password and an unknown account', () => {
		const wrong = signInMessage({
			code: 'INVALID_EMAIL_OR_PASSWORD',
			status: 401
		});
		expect(signInMessage({ status: 401 })).toBe(wrong);
		expect(wrong).not.toMatch(/exist|found|disabled/i);
	});

	it('names a disabled account', () => {
		expect(signInMessage({ code: 'FAILED_TO_CREATE_SESSION', status: 401 })).toMatch(/disabled/);
	});

	it('explains rate limiting and falls back for anything else', () => {
		expect(signInMessage({ status: 429 })).toMatch(/Too many/);
		expect(signInMessage({ status: 500 })).toBe('Sign-in failed. Try again.');
	});
});

describe('safeRedirect', () => {
	it('keeps a path of the app, with query and hash', () => {
		expect(safeRedirect('/library?sort=title#top')).toBe('/library?sort=title#top');
	});

	it('falls back for empty, foreign and malformed targets', () => {
		const targets = [
			null,
			'',
			'library',
			'//evil.example',
			'/\\evil.example',
			'https://evil.example'
		];
		for (const target of targets) {
			expect(safeRedirect(target)).toBe('/');
		}
	});

	it('rejects control characters that turn a path into an external URL', () => {
		expect(safeRedirect('/\t/evil.example')).toBe('/');
		expect(safeRedirect('/\n/evil.example')).toBe('/');
		expect(safeRedirect('/\r/evil.example')).toBe('/');
	});

	it('does not loop through the sign-in or setup pages, with or without a trailing slash', () => {
		expect(safeRedirect('/login?redirectTo=%2F')).toBe('/');
		expect(safeRedirect('/login/')).toBe('/');
		expect(safeRedirect('/login/?redirectTo=%2F')).toBe('/');
		expect(safeRedirect('/setup')).toBe('/');
		expect(safeRedirect('/setup/')).toBe('/');
		expect(safeRedirect('/login', '/home')).toBe('/home');
		expect(safeRedirect('/setup/', '/home')).toBe('/home');
	});

	it('strips a base that an old bookmark still carries', () => {
		expect(safeRedirect('/unseenarr/library?sort=title', '/', '/unseenarr')).toBe(
			'/library?sort=title'
		);
		expect(safeRedirect('/unseenarr/login', '/', '/unseenarr')).toBe('/');
		expect(safeRedirect('/unseenarr/login/', '/', '/unseenarr')).toBe('/');
		expect(safeRedirect('/unseenarr/setup', '/', '/unseenarr')).toBe('/');
	});

	it('keeps a target equal to an app route name when the base has the same name', () => {
		expect(safeRedirect('/library', '/', '/library')).toBe('/library');
		expect(safeRedirect('/library/', '/', '/library')).toBe('/library/');
	});
});

describe('loginRedirectFor', () => {
	it('sends a mid-session 401 to login with the current page as redirectTo', () => {
		expect(loginRedirectFor(401, 'https://example.test/library?sort=title')).toBe(
			'/login?redirectTo=%2Flibrary%3Fsort%3Dtitle'
		);
		expect(loginRedirectFor(401, '/activity')).toBe('/login?redirectTo=%2Factivity');
		expect(loginRedirectFor(401, '/')).toBe('/login?redirectTo=%2F');
	});

	it('ignores other statuses', () => {
		expect(loginRedirectFor(200, '/library')).toBeNull();
		expect(loginRedirectFor(403, '/library')).toBeNull();
		expect(loginRedirectFor(500, '/library')).toBeNull();
	});

	it('does not redirect from the login or setup pages, so their probes cannot loop', () => {
		expect(loginRedirectFor(401, '/login')).toBeNull();
		expect(loginRedirectFor(401, '/login/')).toBeNull();
		expect(loginRedirectFor(401, '/setup?redirectTo=%2Flibrary')).toBeNull();
	});

	it('prefixes login with the sub-path base and strips it from redirectTo', () => {
		expect(loginRedirectFor(401, 'https://example.test/unseenarr/add?type=show', '/unseenarr')).toBe(
			'/unseenarr/login?redirectTo=%2Fadd%3Ftype%3Dshow'
		);
		expect(loginRedirectFor(401, '/unseenarr/login', '/unseenarr')).toBeNull();
		expect(loginRedirectFor(401, '/unseenarr', '/unseenarr')).toBe(
			'/unseenarr/login?redirectTo=%2F'
		);
	});

	it('normalizes a trailing slash on the base', () => {
		expect(loginRedirectFor(401, '/unseenarr/add?type=show', '/unseenarr/')).toBe(
			'/unseenarr/login?redirectTo=%2Fadd%3Ftype%3Dshow'
		);
		expect(loginRedirectFor(401, '/unseenarr/login', '/unseenarr/')).toBeNull();
	});

	it('returns null for a malformed URL instead of throwing', () => {
		expect(loginRedirectFor(401, 'http://[')).toBeNull();
	});
});
