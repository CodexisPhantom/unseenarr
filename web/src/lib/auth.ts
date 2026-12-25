const wrongCredentials = 'Wrong email or password.';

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
 * the sub-path prefix stripped before the path becomes `redirectTo`.
 * `redirectTo` never carries `base`; the login page adds it once before
 * navigating. Returns null for other statuses, and on the login and setup
 * pages, so the `/me` probe on the login page cannot loop.
 */
export function loginRedirectFor(status: number, currentUrl: string, base = ''): string | null {
	if (status !== 401) return null;
	let url: URL;
	try {
		url = new URL(currentUrl, 'http://unseenarr.invalid');
	} catch {
		return null;
	}
	const path =
		base && (url.pathname === base || url.pathname.startsWith(`${base}/`))
			? url.pathname.slice(base.length) || '/'
			: url.pathname;
	const route = path.length > 1 ? path.replace(/\/+$/, '') : path;
	if (route === '/login' || route === '/setup') return null;
	return `${base}/login?redirectTo=${encodeURIComponent(path + url.search)}`;
}

/**
 * `redirectTo` comes from the URL, so only a path of this app is allowed.
 * Anything else, and the sign-in and setup pages themselves, leads to `fallback`.
 */
export function safeRedirect(target: string | null, fallback = '/'): string {
	if (!target?.startsWith('/') || target.startsWith('//') || target.startsWith('/\\')) {
		return fallback;
	}
	const path = target.split(/[?#]/, 1)[0];
	return path === '/login' || path === '/setup' ? fallback : target;
}
