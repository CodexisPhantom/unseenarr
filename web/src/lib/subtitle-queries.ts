import { api } from './api/client.js';
import {
	problemMessage,
	type LanguageProfile,
	type MediaKind,
	type SubtitlesResponse
} from './subtitles.js';

/** Query options shared by every view of a title's subtitles. */
export function subtitlesQueryOptions(kind: MediaKind, id: number) {
	return {
		queryKey: [kind, id, 'subtitles'] as const,
		retry: false,
		queryFn: async (): Promise<SubtitlesResponse> => {
			if (kind === 'movie') {
				const { data, error } = await api.GET('/api/v1/movies/{id}/subtitles', {
					params: { path: { id } }
				});
				if (!data) throw new Error(problemMessage(error ?? {}));
				return data;
			}
			const { data, error } = await api.GET('/api/v1/shows/{id}/subtitles', {
				params: { path: { id } }
			});
			if (!data) throw new Error(problemMessage(error ?? {}));
			return data;
		}
	};
}

/** Query options shared by every reader of the language profiles. */
export function languageProfilesQueryOptions() {
	return {
		queryKey: ['language-profiles'] as const,
		retry: false,
		queryFn: async (): Promise<LanguageProfile[]> => {
			const { data, error } = await api.GET('/api/v1/language-profiles');
			if (!data) throw new Error(problemMessage(error ?? {}));
			return data;
		}
	};
}
