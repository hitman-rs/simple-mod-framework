<script lang="ts">
	import "./app.css"

	import "@shoelace-style/shoelace/dist/themes/dark.css"
	import { setBasePath } from "@shoelace-style/shoelace/dist/utilities/base-path.js"

	import "@fontsource-variable/public-sans/wght.css"
	import "@fontsource/pt-serif/400.css"
	import "@fontsource/pt-serif/400-italic.css"
	import "@fontsource/pt-serif/700.css"
	import "@fontsource/pt-serif/700-italic.css"
	import "@fontsource-variable/fira-code/wght.css"

	setBasePath("shoelace-assets")

	import "@shoelace-style/shoelace/dist/components/button/button.js"
	import "@shoelace-style/shoelace/dist/components/divider/divider.js"
	import "@shoelace-style/shoelace/dist/components/card/card.js"
	import "@shoelace-style/shoelace/dist/components/dialog/dialog.js"
	import "@shoelace-style/shoelace/dist/components/checkbox/checkbox.js"
	import "@shoelace-style/shoelace/dist/components/radio/radio.js"
	import "@shoelace-style/shoelace/dist/components/radio-group/radio-group.js"
	import "@shoelace-style/shoelace/dist/components/input/input.js"
	import "@shoelace-style/shoelace/dist/components/alert/alert.js"
	import "@shoelace-style/shoelace/dist/components/icon/icon.js"
	import "@shoelace-style/shoelace/dist/components/progress-bar/progress-bar.js"
	import "@shoelace-style/shoelace/dist/components/select/select.js"
	import "@shoelace-style/shoelace/dist/components/option/option.js"
	import "@shoelace-style/shoelace/dist/components/tooltip/tooltip.js"
	import "@shoelace-style/shoelace/dist/components/color-picker/color-picker.js"
	import "@shoelace-style/shoelace/dist/components/badge/badge.js"
	import "@shoelace-style/shoelace/dist/components/textarea/textarea.js"

	import "svelte-medium-image-zoom/dist/styles.css"

	import { onDestroy, onMount } from "svelte"
	import { commands } from "$lib/bindings"
	import { goto } from "$app/navigation"
	import { checkModUpdate, getAllMods } from "$lib/mods.svelte"
	import { config, gameInstalls, saveConfig } from "$lib/config.svelte"
	import modUpdateData from "$lib/mod-update-data.svelte"
	import { download } from "@tauri-apps/plugin-upload"
	import { fetch } from "@tauri-apps/plugin-http"
	import * as m from "$lib/paraglide/messages"
	import { overwriteGetLocale, locales } from "$lib/paraglide/runtime"
	import { watch } from "runed"
	import { page } from "$app/state"
	import { listen } from "@tauri-apps/api/event"
	import { saveVersionCache, versionCache } from "$lib/ephemeral.svelte"

	overwriteGetLocale(() => config.uiLocale as (typeof locales)[number])

	interface Props {
		children?: import("svelte").Snippet
	}

	let { children }: Props = $props()

	const unlisten = $state({ run: () => {} })

	onMount(async () => {
		const ipcWorking = { value: false }
		void commands
			.rsGetManifestSchema()
			.then(() => {
				ipcWorking.value = true
			})
			.catch((_) => {
				window.alert(
					"The app is unable to run because of an issue with the install or your operating system. Reinstall SMF into a regular folder on your PC (e.g. a folder in Documents), upgrade to the latest OS version and restart your computer. Otherwise, try running the app as administrator or reset the PC."
				)
			})

		setTimeout(() => {
			if (!ipcWorking.value) {
				window.alert(
					"The app is unable to run because of an issue with the install or your operating system. Reinstall SMF into a regular folder on your PC (e.g. a folder in Documents), upgrade to the latest OS version and restart your computer. Otherwise, try running the app as administrator or reset the PC."
				)
			}
		}, 10000)

		const unlistenScheme = await listen<string>("scheme-request-received", (evt) => {
			if (evt.payload.startsWith("simple-mod-framework://install/")) {
				goto("/download-mod?url=" + encodeURIComponent(evt.payload.replace("simple-mod-framework://install/", "")))
			}
		})

		unlisten.run = () => {
			unlistenScheme()
		}
	})

	onDestroy(() => {
		unlisten.run()
	})

	let startedGatheringData = $state(false)

	let modUpdatesNotification: any = $state()
	$effect(() => {
		if (!startedGatheringData && !config["PLACEHOLDER"] && versionCache.time) {
			startedGatheringData = true
			;(async () => {
				try {
					if ((await gameInstalls).length === 0) {
						noGameDetectedDialog.show()
					}
				} catch (e) {
					console.log("Failed to detect game installs", e)
				}

				try {
					const currentSweetHLVersion = (await commands.rsGetSweetHashListVersion()) || 0

					const sweetHLRepo = "https://github.com/glacier-modding/Game-l10n-Hashes/releases/latest/download"

					const newSweetHLVersion =
						versionCache.versions[`${sweetHLRepo}/version.json`] ||
						String(
							(
								await (
									await fetch(`${sweetHLRepo}/version.json`, {
										method: "GET"
									})
								).json()
							).version
						)
					versionCache.versions[`${sweetHLRepo}/version.json`] = newSweetHLVersion

					if (currentSweetHLVersion < +newSweetHLVersion) {
						await download(`${sweetHLRepo}/hash_list.g2sw`, "sweet_hash_list.g2sw")
					}
				} catch (e) {
					console.log("Failed to update hash lists", e)
				}

				try {
					for (const mod of await getAllMods()) {
						await checkModUpdate(mod)
					}
				} catch (e) {
					console.log("Failed to check for mod updates", e)
				}
			})()
		}
	})

	$effect(() => {
		if (modUpdatesNotification) {
			if (page.url.pathname !== "/" && modUpdateData.modBeingChecked !== null && !modUpdatesNotification.open) {
				modUpdatesNotification.toast()
			} else if ((page.url.pathname === "/" || modUpdateData.modBeingChecked === null) && modUpdatesNotification.open) {
				modUpdatesNotification.hide()
			}
		}
	})

	watch(
		() => $state.snapshot(config),
		() => void saveConfig()
	)

	watch(
		() => $state.snapshot(versionCache),
		() => void saveVersionCache()
	)

	let noGameDetectedDialog: any = $state()
</script>

<sl-dialog label={m.NoGameDetected()} bind:this={noGameDetectedDialog}>
	{m.NoGameDetectedDesc()}

	<sl-button
		slot="footer"
		variant="primary"
		onclick={() => {
			noGameDetectedDialog.hide()
		}}
	>
		{m.OKButton()}
	</sl-button>
</sl-dialog>

{#if page.url.pathname !== "/deploy"}
	<div class="px-16 pt-8 mb-2 2xl:mb-4 flex flex-wrap gap-4 text-lg 2xl:text-xl underline-offset-4 decoration-2">
		<!-- Decoration colour has to be duplicated because Webkit on Linux won't allow it to be on the parent -->
		<a href="/" class="decoration-primary-400" class:underline={page.url.pathname === "/"}>{m.HomePage()}</a>
		<a href="/mods" class="decoration-primary-400" class:underline={page.url.pathname === "/mods" || page.url.pathname === "/mod-options"}>{m.ModsPage()}</a>
		<a href="/profiles" class="decoration-primary-400" class:underline={page.url.pathname === "/profiles"}>{m.Profiles()}</a>
		<a href="/settings" class="decoration-primary-400" class:underline={page.url.pathname === "/settings"}>{m.SettingsPage()}</a>
		<a href="/credits" class="decoration-primary-400" class:underline={page.url.pathname === "/credits"}>{m.CreditsPage()}</a>
	</div>
{/if}

<div class="px-16 w-full">
	{@render children?.()}
</div>

<sl-alert variant="primary" bind:this={modUpdatesNotification}>
	<h4 class="text-xl font-bold">{m.CheckingModUpdates()}</h4>
	{#if modUpdateData.modBeingChecked}{m.CheckingModUpdate({ mod: modUpdateData.modBeingChecked })}{/if}
</sl-alert>

<style>
	:global(#sveltekit-body) {
		font-family: "Public Sans Variable", sans-serif;
		--sl-font-sans: "Public Sans Variable", sans-serif;
		--sl-font-serif: "PT Serif", serif;
		--sl-font-mono: "Fira Code Variable", monospace;

		--sl-color-primary-950: rgb(243 251 255);
		--sl-color-primary-900: rgb(214 240 255);
		--sl-color-primary-800: rgb(181 229 255);
		--sl-color-primary-700: rgb(143 216 255);
		--sl-color-primary-600: rgb(89 196 255);
		--sl-color-primary-500: rgb(6 167 255);
		--sl-color-primary-400: rgb(0 138 213);
		--sl-color-primary-300: rgb(0 113 175);
		--sl-color-primary-200: rgb(0 94 145);
		--sl-color-primary-100: rgb(0 67 103);
		--sl-color-primary-50: rgb(0 42 64);

		background-color: var(--sl-color-neutral-0);
		color: white;
		color-scheme: dark;
	}

	:global(.changelog h1) {
		font-size: 1.5rem;
		font-weight: 700;
		@apply mb-2;
	}

	:global(.changelog h2) {
		font-size: 1.25rem;
		font-weight: 700;
		@apply mb-1;
	}

	:global(.changelog h1:not(:first-child)) {
		@apply mt-2;
	}

	:global(.changelog h2:not(:first-child)) {
		@apply mt-2;
	}

	:global(.changelog h3) {
		font-weight: 700;
	}

	:global(.changelog li) {
		list-style-position: inside;
		list-style-type: disclosure-closed;
	}

	:global(code) {
		font-family: "Fira Code Variable", monospace;
	}

	:global(sl-dialog.noClose::part(close-button)) {
		display: none;
	}

	:global(.sl-toast-stack) {
		top: auto;
		bottom: 2rem;
	}

	:global([data-smiz-modal-overlay="visible"]) {
		@apply bg-black/80;
	}
</style>
