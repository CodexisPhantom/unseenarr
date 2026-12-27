<script lang="ts">
	import { QueryClient, QueryClientProvider } from '@tanstack/svelte-query';
	import type { Snippet } from 'svelte';

	let { children, client }: { children: Snippet; client?: QueryClient } = $props();

	const fallbackClient = new QueryClient();
	const queryClient = $derived(client ?? fallbackClient);
</script>

<QueryClientProvider client={queryClient}>{@render children()}</QueryClientProvider>
