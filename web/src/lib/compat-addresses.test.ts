import { describe, expect, it } from 'vite-plus/test';
import {
	availableProfiles,
	copyForSeerr,
	mediaKindLabel,
	moveProfile,
	urlBase,
	type CompatAddress,
	type QualityProfile
} from './compat-addresses.js';

const profile = (id: number, name: string, mediaKind: string): QualityProfile =>
	({
		id,
		name,
		mediaKind,
		createdAt: '',
		updatedAt: '',
		language: 'any',
		cutoff: 7,
		upgradeAllowed: true,
		minFormatScore: 0,
		cutoffFormatScore: 0,
		minUpgradeFormatScore: 1,
		items: [],
		protocolPreference: null,
		qualitySizes: [],
		formatScores: []
	}) as QualityProfile;

const address = (
	id: number,
	mediaKind: string,
	slug: string,
	profiles: { id: number; name: string }[]
): CompatAddress => ({
	id,
	mediaKind,
	slug,
	profiles,
	createdAt: '',
	updatedAt: ''
});

describe('compat addresses', () => {
	it('builds the Seerr URL base and copy text', () => {
		expect(urlBase('movie', '4k')).toBe('/radarr/4k');
		expect(urlBase('show', 'hd')).toBe('/sonarr/hd');
		expect(mediaKindLabel('movie')).toBe('Movies');
		expect(mediaKindLabel('show')).toBe('TV shows');
		const entry = address(1, 'movie', 'hd', [
			{ id: 1, name: 'HD' },
			{ id: 2, name: 'Anime HD' }
		]);
		expect(copyForSeerr(entry)).toBe(
			'URL base: /radarr/hd\nQuality profiles: HD, Anime HD'
		);
	});

	it('moves profiles and keeps the same array on an out of range index', () => {
		expect(moveProfile([1, 2, 3], 2, 0)).toEqual([3, 1, 2]);
		expect(moveProfile([1, 2], 0, 1)).toEqual([2, 1]);
		expect(moveProfile([1, 2], 9, 0)).toEqual([1, 2]);
	});

	it('offers only same-kind profiles not used by another address', () => {
		const profiles = [
			profile(1, 'HD', 'movie'),
			profile(2, '4K', 'movie'),
			profile(3, 'Anime', 'movie'),
			profile(4, 'Show HD', 'show')
		];
		const addresses = [
			address(1, 'movie', 'hd', [{ id: 1, name: 'HD' }]),
			address(2, 'movie', '4k', [{ id: 2, name: '4K' }])
		];
		expect(availableProfiles(profiles, addresses, null, 'movie', [])).toEqual([
			profiles[2]
		]);
		// Editing address 1 makes its own profile available again.
		expect(availableProfiles(profiles, addresses, addresses[0], 'movie', [])).toEqual([
			profiles[2],
			profiles[0]
		]);
		expect(availableProfiles(profiles, addresses, null, 'show', [])).toEqual([
			profiles[3]
		]);
	});
});
