import { moveItem } from './profiles.js';
import { changedNumber } from './settings-forms.js';
import type { components } from './api/schema.js';

export type LanguageProfile = components['schemas']['LanguageProfile'];
export type LanguageItem = components['schemas']['LanguageItem'];
export type SubtitleKind = components['schemas']['SubtitleKind'];
export type Subtitle = components['schemas']['Subtitle'];
export type MovieSubtitles = components['schemas']['MovieSubtitles'];
export type ShowSubtitles = components['schemas']['ShowSubtitles'];
export type SubtitlesResponse = MovieSubtitles | ShowSubtitles;
export type MediaKind = 'movie' | 'show';
export type SubtitleSettings = components['schemas']['SubtitleSettings'];
export type SubtitleSettingsPatch = components['schemas']['SubtitleSettingsPatch'];
export type SubtitleCandidate = components['schemas']['SubtitleCandidate'];
export type DownloadSubtitle = components['schemas']['DownloadSubtitle'];

export const subtitleKinds: readonly { value: SubtitleKind; label: string }[] = [
	{ value: 'normal', label: 'Normal' },
	{ value: 'hi', label: 'Hearing impaired' },
	{ value: 'forced', label: 'Forced' }
];

export function kindLabel(kind: string): string {
	return subtitleKinds.find((candidate) => candidate.value === kind)?.label ?? kind;
}

/** `en`, `en (hearing impaired)` or `fr (forced)`. */
export function itemLabel(item: LanguageItem): string {
	const kind = kindLabel(item.kind).toLowerCase();
	return item.kind === 'normal' ? item.language : `${item.language} (${kind})`;
}

/** Wanted subtitles in preference order, for a table cell. */
export function itemsSummary(items: readonly LanguageItem[]): string {
	return items.map(itemLabel).join(', ');
}

/** The cutoff item of a profile, or what looking for every item says. */
export function cutoffLabel(profile: Pick<LanguageProfile, 'items' | 'cutoff'>): string {
	if (profile.cutoff == null) return 'Every item';
	const item = profile.items[profile.cutoff];
	return item ? itemLabel(item) : '—';
}

/** A name for a stored subtitle kind, which the API sends as plain text. */
export function sourceLabel(subtitle: Pick<Subtitle, 'provider'>): string {
	return subtitle.provider ? subtitle.provider : 'On disk';
}

/** Message for a finished scan that found nothing, or an empty string when it found subtitles. */
export function scanFinishedMessage(subtitleCount: number): string {
	return subtitleCount === 0 ? 'Scan finished, no subtitles found.' : '';
}

/** The video file a subtitle belongs to, whether it is a movie or episode file. */
export function subtitleFileId(
	subtitle: Pick<Subtitle, 'movieFileId' | 'episodeFileId'>
): number | null {
	return subtitle.movieFileId ?? subtitle.episodeFileId ?? null;
}

/**
 * Subtitles ordered by the video file they belong to (in `fileIds` order,
 * unknown files last), then by file name.
 */
export function sortSubtitles(
	subtitles: readonly Subtitle[],
	fileIds: readonly number[]
): Subtitle[] {
	const rank = (subtitle: Subtitle) => {
		const fileId = subtitleFileId(subtitle);
		if (fileId == null) return fileIds.length;
		const index = fileIds.indexOf(fileId);
		return index === -1 ? fileIds.length : index;
	};
	return [...subtitles].sort(
		(a, b) => rank(a) - rank(b) || a.relativePath.localeCompare(b.relativePath)
	);
}

/** The API problem as one message, with field errors when the server sent any. */
export function problemMessage(error: {
	detail?: string | null;
	title?: string | null;
	errors?: Array<{ field: string; message: string }> | null;
}): string {
	if (error.errors && error.errors.length > 0) {
		return error.errors.map((entry) => `${entry.field}: ${entry.message}`).join('; ');
	}
	return error.detail ?? error.title ?? 'The request failed.';
}

/** A lower case ISO 639-1 code, with an upper case region (`en`, `pt-BR`). */
export function isLanguageCode(text: string): boolean {
	const [language, region, ...rest] = text.split('-');
	if (rest.length > 0) return false;
	if (!/^[a-z]{2}$/.test(language)) return false;
	return region === undefined || /^[A-Z]{2}$/.test(region);
}

/** A wanted subtitle in a draft. `id` keys the row in the form; it is never sent to the API. */
export interface DraftItem extends LanguageItem {
	id: string;
}

let draftItemCounter = 0;

function nextDraftItemId(): string {
	draftItemCounter += 1;
	return `draft-item-${draftItemCounter}`;
}

export function newDraftItem(language = 'en', kind: SubtitleKind = 'normal'): DraftItem {
	return { id: nextDraftItemId(), language, kind };
}

export interface Draft {
	name: string;
	items: DraftItem[];
	/** Index into `items`; null looks for every item. */
	cutoff: number | null;
}

export function draftOf(profile: LanguageProfile | null): Draft {
	if (!profile) return { name: '', items: [newDraftItem()], cutoff: null };
	return {
		name: profile.name,
		items: profile.items.map((item) => ({ ...item, id: nextDraftItemId() })),
		cutoff: profile.cutoff ?? null
	};
}

export type LanguageProfileInput = components['schemas']['NewLanguageProfile'];

/** The body to send for a draft, without the form-only row ids. */
export function draftPayload(draft: Draft): LanguageProfileInput {
	return {
		name: draft.name.trim(),
		items: draft.items.map((item) => ({ language: item.language.trim(), kind: item.kind })),
		cutoff: draft.cutoff
	};
}

/** The first rule the draft breaks, as the server words it, or an empty string. */
export function draftProblem(draft: Draft): string {
	if (!draft.name.trim()) return 'The name must not be empty.';
	if (draft.items.length === 0) return 'Add at least one wanted subtitle.';
	const seen = new Set<string>();
	for (const item of draft.items) {
		if (!isLanguageCode(item.language))
			return `\`${item.language}\` is not a language code such as \`en\` or \`pt-BR\`.`;
		const key = `${item.language}|${item.kind}`;
		if (seen.has(key)) return `The list repeats ${itemLabel(item)}.`;
		seen.add(key);
	}
	if (draft.cutoff !== null && (draft.cutoff < 0 || draft.cutoff >= draft.items.length))
		return 'Choose a cutoff that is in the list.';
	return '';
}

/** The draft with the item at `from` moved to `to`; the cutoff follows its item. */
export function moveDraftItem(draft: Draft, from: number, to: number): Draft {
	const items = moveItem(draft.items, from, to);
	let cutoff = draft.cutoff;
	if (cutoff !== null) {
		if (cutoff === from) cutoff = to;
		else if (from < to && cutoff > from && cutoff <= to) cutoff -= 1;
		else if (to < from && cutoff >= to && cutoff < from) cutoff += 1;
	}
	return { ...draft, items, cutoff };
}

/** The draft without the item at `index`. A removed cutoff looks for every item. */
export function removeDraftItem(draft: Draft, index: number): Draft {
	const items = draft.items.filter((_, i) => i !== index);
	let cutoff = draft.cutoff;
	if (cutoff !== null) {
		if (cutoff === index) cutoff = null;
		else if (cutoff > index) cutoff -= 1;
	}
	return { ...draft, items, cutoff };
}

export interface SettingsDraft {
	defaultProfileId: number | null;
	minimumScore: number | null;
	excludeMachineTranslated: boolean;
	/** Empty keeps the stored secret. */
	apiKey: string;
	username: string;
	password: string;
}

export function settingsDraftOf(settings: SubtitleSettings): SettingsDraft {
	return {
		defaultProfileId: settings.defaultProfileId ?? null,
		minimumScore: settings.minimumScore,
		excludeMachineTranslated: settings.excludeMachineTranslated,
		apiKey: '',
		username: '',
		password: ''
	};
}

/** The first rule the settings draft breaks, or an empty string. */
export function settingsProblem(draft: SettingsDraft): string {
	if (
		draft.minimumScore === null ||
		!Number.isInteger(draft.minimumScore) ||
		draft.minimumScore < 0 ||
		draft.minimumScore > 100
	)
		return 'Minimum score must be a whole number between 0 and 100.';
	return '';
}

/**
 * The fields to send: only what changed. A secret is sent only when a new
 * one was typed; an empty secret field keeps the stored one. A field the
 * environment sets is never sent: the server refuses it.
 */
export function settingsChanges(
	draft: SettingsDraft,
	settings: SubtitleSettings
): SubtitleSettingsPatch {
	const body: SubtitleSettingsPatch = {};
	if (
		draft.defaultProfileId !== (settings.defaultProfileId ?? null) &&
		!settings.overridden.includes('defaultProfileId')
	) {
		body.defaultProfileId = draft.defaultProfileId;
	}
	if (
		changedNumber(draft.minimumScore, settings.minimumScore) &&
		!settings.overridden.includes('minimumScore')
	) {
		body.minimumScore = draft.minimumScore;
	}
	if (
		draft.excludeMachineTranslated !== settings.excludeMachineTranslated &&
		!settings.overridden.includes('excludeMachineTranslated')
	) {
		body.excludeMachineTranslated = draft.excludeMachineTranslated;
	}
	if (draft.apiKey.trim() && !settings.overridden.includes('apiKey'))
		body.apiKey = draft.apiKey.trim();
	if (draft.username.trim() && !settings.overridden.includes('username'))
		body.username = draft.username.trim();
	if (draft.password.trim() && !settings.overridden.includes('password'))
		body.password = draft.password.trim();
	return body;
}

/**
 * The patch that removes the stored OpenSubtitles username and password.
 * The API removes a secret sent as an empty value and keeps one that is
 * absent, so both fields are sent empty; `hasCredentials` is true only when
 * both are stored, which would hide removal of a lone stored secret. A
 * field the environment sets is left out: the server refuses the whole
 * patch for it.
 */
export function credentialsRemovalPatch(settings: SubtitleSettings): SubtitleSettingsPatch {
	const body: SubtitleSettingsPatch = {};
	if (!settings.overridden.includes('username')) body.username = '';
	if (!settings.overridden.includes('password')) body.password = '';
	return body;
}

/**
 * The provider, language and kind that name one manual-search candidate.
 * A download asks for exactly these three, so they are what the dialog
 * remembers per candidate.
 */
export function candidateKey(
	candidate: Pick<SubtitleCandidate, 'providerId' | 'language' | 'kind'>
): string {
	return `${candidate.providerId}|${candidate.language}|${candidate.kind}`;
}

/** The badges worth showing next to a candidate release. */
export function candidateFlags(candidate: SubtitleCandidate): string[] {
	const flags: string[] = [];
	if (candidate.hashMatch) flags.push('Hash match');
	if (candidate.trusted) flags.push('Trusted');
	if (candidate.machineTranslated) flags.push('Machine translated');
	return flags;
}

/** Whether a video file already has a subtitle of this language and kind. */
export function fileHasSubtitle(
	subtitles: readonly Subtitle[],
	fileId: number,
	language: string,
	kind: string
): boolean {
	return subtitles.some(
		(subtitle) =>
			subtitleFileId(subtitle) === fileId &&
			subtitle.language === language &&
			subtitle.kind === kind
	);
}

/** The profile items Unseenarr looks for: every item up to and including the cutoff. */
export function wantedItems(profile: Pick<LanguageProfile, 'items' | 'cutoff'>): LanguageItem[] {
	if (profile.cutoff == null) return [...profile.items];
	return profile.items.slice(0, profile.cutoff + 1);
}

/** Wanted subtitles of a profile that a video file does not have yet. */
export function missingSubtitles(
	profile: Pick<LanguageProfile, 'items' | 'cutoff'> | null | undefined,
	subtitles: readonly Subtitle[],
	fileId: number
): LanguageItem[] {
	if (!profile) return [];
	return wantedItems(profile).filter(
		(item) => !fileHasSubtitle(subtitles, fileId, item.language, item.kind)
	);
}

/** The body a manual download sends for one candidate. */
export function downloadBody(candidate: SubtitleCandidate): DownloadSubtitle {
	return { providerId: candidate.providerId, language: candidate.language, kind: candidate.kind };
}

/**
 * Whether a candidate's Download button must stay disabled: it was already
 * downloaded in this dialog, a download is running, or the file already
 * has this language and kind (the API refuses those with 409).
 */
export function isDownloadDisabled(
	downloaded: boolean,
	pending: boolean,
	alreadyPresent: boolean
): boolean {
	return downloaded || pending || alreadyPresent;
}

/** The Download button text for its current state. */
export function downloadLabel(downloaded: boolean, pending: boolean): string {
	if (downloaded) return 'Downloaded';
	if (pending) return 'Downloading…';
	return 'Download';
}

/** The confirmation shown after a manual download. */
export function downloadedMessage(subtitle: Subtitle): string {
	return `Downloaded ${subtitle.relativePath}.`;
}

/** A candidate rating such as `4.7`, or a dash when there is none. */
export function formatRating(rating: number): string {
	return Number.isFinite(rating) ? rating.toFixed(1) : '—';
}

/**
 * The problem with a manual-search language filter, or an empty string.
 * An empty filter searches every language.
 */
export function searchLanguageProblem(language: string): string {
	const trimmed = language.trim();
	if (trimmed === '') return '';
	return isLanguageCode(trimmed)
		? ''
		: `\`${trimmed}\` is not a language code such as \`en\` or \`pt-BR\`.`;
}
