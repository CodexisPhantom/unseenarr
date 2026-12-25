import { error, redirect } from '@sveltejs/kit';
import { resolve } from '$app/paths';
import { api, skipAuthRedirect } from '#lib/api/client.js';
import { loginRedirectFor } from '#lib/auth.js';
import { needsTwoFactorSetup } from '#lib/auth-security.js';
import { basePath } from '#lib/base-path.js';
import { session } from '#lib/session.svelte.js';
import type { LayoutLoad } from './$types';

// Until the Owner exists, the API answers 503 `setup_required`
// (docs/15-permissions.md, "First run"). Then every page needs a session.
export const load: LayoutLoad = async ({ url }) => {
	const { data: setup } = await api.GET('/api/v1/setup');
	if (setup?.required) redirect(307, resolve('setup'));

	// The layout owns this 401 redirect so client-side navigation keeps the
	// page that was requested, not the old `window.location.href`.
	const { data: me, response } = await api.GET('/api/v1/me', skipAuthRedirect);
	if (response.status === 401) {
		const target = loginRedirectFor(response.status, url.href, basePath());
		if (target) redirect(307, target);
	}
	if (!me) error(response.status, 'The current user could not be loaded.');
	session.me = me;
	// Enforcement (#325): an unenrolled user goes to the security section on
	// the settings page, the one place that works while the API refuses the
	// rest. Enrolment itself runs on the library's auth routes.
	if (needsTwoFactorSetup(me.user) && url.pathname !== resolve('settings')) {
		redirect(307, resolve('settings'));
	}
};
