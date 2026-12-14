import { api } from './api/client.js';
import type { components } from './api/schema.js';

export type Me = components['schemas']['Me'];
export type Permission = components['schemas']['Permission'];

/**
 * The signed-in user from `GET /api/v1/me`. Presentation only: the server
 * enforces every permission (docs/16-frontend.md).
 */
class Session {
	me = $state<Me | null>(null);

	can(permission: Permission): boolean {
		return this.me?.permissions.includes(permission) ?? false;
	}

	/** Whether the user holds `permission` in the selected library. */
	canInLibrary(permission: Permission, libraryId: number): boolean {
		const grant = this.me?.scopedPermissions.find((entry) => entry.permission === permission);
		return grant !== undefined && (grant.libraryIds == null || grant.libraryIds.includes(libraryId));
	}

	/** True when the user holds at least one of `permissions`. */
	canAny(permissions: readonly Permission[]): boolean {
		return permissions.some((permission) => this.can(permission));
	}

	/** Reloads `/api/v1/me` and updates the cached user, roles and permissions. */
	async load(): Promise<Me | null> {
		try {
			const { data, response } = await api.GET('/api/v1/me');
			if (data) {
				this.me = data;
				return data;
			}
			if (response.status === 401) {
				this.me = null;
			}
		} catch {
			// Ignore transient network errors; a later reconnect or request will resync.
		}
		return null;
	}
}

export const session = new Session();
