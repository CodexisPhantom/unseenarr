<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { api } from '#lib/api/client.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import { session } from '#lib/session.svelte.js';
	import { withShowMonitored, type Show } from '#lib/shows.js';

	let { show, onerror }: { show: Show; onerror?: (message: string) => void } = $props();

	const queryClient = useQueryClient();

	/** Writes the new state into the cached list and detail, so the switch moves at once. */
	function patchCache(monitored: boolean) {
		queryClient.setQueryData<Show[]>(['shows'], (list) =>
			list?.map((s) => (s.id === show.id ? withShowMonitored(s, monitored) : s))
		);
		queryClient.setQueryData<Show>(['show', show.id], (one) =>
			one ? withShowMonitored(one, monitored) : one
		);
	}

	const toggle = createMutation(() => ({
		mutationFn: async (monitored: boolean) => {
			const { error } = await api.PATCH('/api/v1/shows/{id}', {
				params: { path: { id: show.id } },
				body: { monitored }
			});
			if (error) throw new Error(error.detail ?? error.title);
		},
		onMutate: async (monitored: boolean) => {
			await queryClient.cancelQueries({ queryKey: ['shows'] });
			patchCache(monitored);
			return { was: !monitored };
		},
		onError: (error, _monitored, context) => {
			if (context) patchCache(context.was);
			onerror?.(error.message);
		},
		onSettled: () => {
			queryClient.invalidateQueries({ queryKey: ['shows'] });
			queryClient.invalidateQueries({ queryKey: ['show', show.id] });
		}
	}));
</script>

<Switch
	size="sm"
	aria-label={`Monitor ${show.title}`}
	checked={show.monitored}
	disabled={!session.can('library:edit')}
	onCheckedChange={(on) => toggle.mutate(on)}
/>
