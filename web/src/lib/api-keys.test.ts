import { describe, expect, it } from 'vite-plus/test';
import { apiKeyPresets, lastUsed, maskedKey, presetPermissions } from './api-keys.js';
import type { Permission } from './session.svelte.js';

describe('lastUsed', () => {
	it('says Never when the key was not used', () => {
		expect(lastUsed(null)).toBe('Never');
		expect(lastUsed(undefined)).toBe('Never');
		expect(lastUsed('not a date')).toBe('Never');
	});
	it('formats a timestamp', () => {
		expect(lastUsed('2026-11-24T10:00:00.000Z')).not.toBe('Never');
	});
});
describe('maskedKey', () => {
	it('shows the prefix only', () => {
		expect(maskedKey('ab12cd34')).toBe('ab12cd34…');
	});
});

const preset = (name: string) => apiKeyPresets.find((entry) => entry.name === name)!;

describe('apiKeyPresets', () => {
	it('offers every read permission for a read-only key', () => {
		expect(preset('Read-only').permissions).toEqual([
			'library:read',
			'queue:read',
			'indexers:read',
			'clients:read',
			'profiles:read',
			'settings:read'
		]);
	});

	it('describes the clients and settings reads in the read-only preset', () => {
		expect(preset('Read-only').description).toBe(
			'Browse the library and see downloads, indexers, clients, profiles and settings.'
		);
	});

	it('matches the documented Seerr permission list', () => {
		expect(preset('Seerr').permissions).toEqual([
			'settings:read',
			'profiles:read',
			'library:read',
			'library:edit',
			'library:add',
			'library:delete',
			'search:run',
			'queue:read'
		]);
	});

	it('drops permissions the signed-in user does not hold', () => {
		const held = new Set<Permission>(['library:read', 'queue:read']);
		expect(presetPermissions(preset('Seerr'), (permission) => held.has(permission))).toEqual([
			'library:read',
			'queue:read'
		]);
	});
});
