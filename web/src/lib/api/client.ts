import createClient from 'openapi-fetch';
import { loginRedirectFor } from '../auth.js';
import { basePath } from '../base-path.js';
import type { paths } from './schema.js';

// The one API client. Components never call `fetch` directly (docs/16-frontend.md).
// The base path is injected at serve time for sub-path hosting.
export const api = createClient<paths>({ baseUrl: basePath() });

// A 401 mid-session (the sign-in expired or was revoked) sends the user to
// /login from here, so every request is covered, not only the layout load
// and `session.load()`. A full navigation keeps the guard stateless: the
// login and setup pages are exempt (see `loginRedirectFor`).
api.use({
	onResponse({ response }) {
		if (typeof window === 'undefined') return;
		const target = loginRedirectFor(response.status, window.location.href, basePath());
		if (target) window.location.assign(target);
	}
});
