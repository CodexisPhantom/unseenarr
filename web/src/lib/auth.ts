import { normalizeBase } from './base-path.js';

const wrongCredentials = 'Wrong email or password.';
const APP_ORIGIN = 'http://unseenarr.invalid';

function routeOf(path: string): string {
	const trimmed = path.replace(/\/+$/, '');
	return trimmed === '' ? '/' : trimmed;
}

// Codes of the auth library. `FAILED_TO_CREATE_SESSION` is what a disabled
// user gets, after the password was right (crates/api/tests/auth.rs).
const messages: Record<string, string> = {
	INVALID_EMAIL_OR_PASSWORD: wrongCredentials,
	FAILED_TO_CREATE_SESSION: 'This account is disabled. Ask the Owner to enable it.'
};

/**
 * The message for a failed sign-in. Unknown accounts and wrong passwords
 * share one message, so the form does not reveal which accounts exist.
 */
export function signInMessage(error: { code?: string; status: number }): string {
	if (error.code && messages[error.code]) return messages[error.code];
	if (error.status === 401) return wrongCredentials;
	if (error.status === 429) return 'Too many attempts. Wait a moment and try again.';
	return 'Sign-in failed. Try again.';
}

/**
 * Where a 401 sends the user (docs/16-frontend.md, "API client").
 * `currentUrl` may be absolute (`window.location.href`) or a path; `base` is
 * the sub-path prefix stripped before the path becomes `redirectTo`. A base
 * with a trailing slash is normalized. `redirectTo` never carries `base`;
 * the login page adds it once before navigating. Returns null for other
 * statuses, and on the login and setup pages, so the `/me` probe on the login
 * page cannot loop. Trailing slashes do not hide the login or setup page.
 */
export function loginRedirectFor(status: number, currentUrl: string, base = ''): string | null {
	if (status !== 401) return null;
	const normalizedBase = normalizeBase(base);
	let url: URL;
	try {
		url = new URL(currentUrl, APP_ORIGIN);
	} catch {
		return null;
	}
	const path =
		normalizedBase &&
		(url.pathname === normalizedBase || url.pathname.startsWith(`${normalizedBase}/`))
			? url.pathname.slice(normalizedBase.length) || '/'
			: url.pathname;
	const route = routeOf(path);
	if (route === '/login' || route === '/setup') return null;
	return `${normalizedBase}/login?redirectTo=${encodeURIComponent(path + url.search)}`;
}

/**
 * `redirectTo` comes from the URL, so only a path of this app is allowed.
 * Anything else, and the sign-in and setup pages themselves, leads to `fallback`.
 * The target must keep the app origin after URL parsing, so a control
 * character such as a tab before `//evil.example` cannot become an external
 * redirect. Trailing slashes do not hide the login or setup page.
 *
 * Under a sub-path install the target is base-less. An old bookmark that
 * still carries the base prefix is accepted and the prefix is stripped once,
 * but only when the target continues after the base (`/unseenarr/library`).
 * A target equal to the base (`/library` with base `/library`, with or without
 * a trailing slash) is left unchanged, because the base can also be an app
 * route name. The login page adds the base once before navigating.
 */
export function safeRedirect(target: string | null, fallback = '/', base = ''): string {
	if (!target?.startsWith('/') || target.startsWith('//') || target.startsWith('/\\')) {
		return fallback;
	}
	let url: URL;
	try {
		url = new URL(target, APP_ORIGIN);
	} catch {
		return fallback;
	}
	if (url.origin !== APP_ORIGIN) return fallback;

	const normalizedBase = normalizeBase(base);
	let path = url.pathname;
	if (
		normalizedBase &&
		path.startsWith(`${normalizedBase}/`) &&
		path.slice(normalizedBase.length) !== '/'
	) {
		path = path.slice(normalizedBase.length);
	}
	const route = routeOf(path);
	if (route === '/login' || route === '/setup') return fallback;
	if (!path.startsWith('/') || path.startsWith('//')) return fallback;
	return path + url.search + url.hash;
}
