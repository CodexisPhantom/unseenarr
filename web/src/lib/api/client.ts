import createClient from 'openapi-fetch';
import { loginRedirectFor } from '../auth.js';
import { basePath } from '../base-path.js';
import type { paths } from './schema.js';

/** Request option for a call whose caller redirects on 401 itself. */
export const skipAuthRedirect = { skipAuthRedirect: true } as const;

// The one API client. Components never call `fetch` directly (docs/16-frontend.md).
// The base path is injected at serve time for sub-path hosting.
export const api = createClient<paths>({ baseUrl: basePath() });

// A 401 mid-session (the sign-in expired or was revoked) sends the user to
// /login from here, so every request is covered, not only `session.load()`.
// The `(app)` layout marks its `/me` probe to opt out, because its redirect
// uses the page being navigated to instead of the old `window.location.href`.
// A full navigation keeps the guard stateless: the login and setup pages are
// exempt (see `loginRedirectFor`).
api.use({
	onResponse({ request, response }) {
		if (typeof window === 'undefined') return;
		if ((request as Request & { skipAuthRedirect?: boolean }).skipAuthRedirect) return;
		const target = loginRedirectFor(response.status, window.location.href, basePath());
		if (target) window.location.assign(target);
	}
});
