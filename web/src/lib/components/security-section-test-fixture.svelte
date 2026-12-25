<script lang="ts">
	import { QueryClientProvider } from '@tanstack/svelte-query';
	import type { QueryClient } from '@tanstack/svelte-query';
	import SecuritySection from '#lib/components/security-section.svelte';

	let { client }: { client: QueryClient } = $props();
</script>

<QueryClientProvider {client}>
	<SecuritySection />
</QueryClientProvider>
