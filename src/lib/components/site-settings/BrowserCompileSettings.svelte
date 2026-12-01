<script lang="ts">
	import { onMount } from 'svelte';
	import Icon from '@iconify/svelte/dist/OfflineIcon.svelte';
	import SettingsHeader from '#lib/components/settings/SettingsHeader.svelte';
	import SettingsCard from '#lib/components/settings/SettingsCard.svelte';
	import SettingsRow from '#lib/components/settings/SettingsRow.svelte';
	import { primaryButtonClass, secondaryButtonClass } from '#lib/ts/ui/settings';
	import { fetchBrowserCompilePolicy, saveBrowserCompilePolicy, type BrowserCompilePolicy } from '#lib/ts/preview/browser-policy';

	let policy = $state<BrowserCompilePolicy | null>(null);
	let saved = $state<BrowserCompilePolicy | null>(null);
	let loadError = $state('');
	let saving = $state(false);
	let message = $state<{ kind: 'success' | 'error'; text: string } | null>(null);
	let hasChanges = $derived(!!policy && !!saved && policy.mode !== saved.mode);

	function apply(value: BrowserCompilePolicy) {
		policy = { ...value };
		saved = { ...value };
	}

	async function save() {
		if (!policy) return;
		saving = true;
		message = null;
		try {
			apply(await saveBrowserCompilePolicy(policy));
			message = { kind: 'success', text: 'Settings saved.' };
		} catch (error) {
			message = { kind: 'error', text: (error as Error).message };
		}
		saving = false;
	}

	onMount(() => fetchBrowserCompilePolicy().then(apply).catch((error) => (loadError = (error as Error).message)));
</script>

<SettingsHeader
	title="Typst compilation"
	description="Choose where live Typst previews and preview synchronization are compiled. Exports, API rendering, public links and LaTeX remain on the server."
	icon="mdi:web"
/>

{#if loadError}
	<p class="text-sm text-[var(--color-danger)]">{loadError}</p>
{:else if !policy}
	<p class="flex items-center gap-2 text-sm text-[var(--color-ink-muted)]"><Icon icon="mdi:loading" class="animate-spin" /> Loading...</p>
{:else}
	<SettingsCard title="Live preview compiler">
		<SettingsRow label="Compile in the browser" description="Recommended. WebAssembly uses the viewer's device and falls back to the server if the browser compiler cannot start. Files, private packages and remote resources are still authorized and delivered by this server.">
			<select bind:value={policy.mode} class="rounded-lg border border-[var(--color-border)] bg-[var(--color-surface)] px-3 py-2 text-sm text-[var(--color-ink)]">
				<option value="browser">Browser (WebAssembly)</option>
				<option value="server">Server</option>
			</select>
		</SettingsRow>
		{#snippet footer()}
			{#if message}<p class="mr-auto text-xs font-medium {message.kind === 'success' ? 'text-[var(--color-success)]' : 'text-[var(--color-danger)]'}">{message.text}</p>{/if}
			<button onclick={() => saved && apply(saved)} disabled={!hasChanges || saving} class={secondaryButtonClass}>Discard</button>
			<button onclick={save} disabled={!hasChanges || saving} class={primaryButtonClass}>
				<Icon icon={saving ? 'mdi:loading' : 'mdi:content-save-outline'} class="text-base {saving ? 'animate-spin' : ''}" />
				{saving ? 'Saving...' : 'Save settings'}
			</button>
		{/snippet}
	</SettingsCard>
{/if}
