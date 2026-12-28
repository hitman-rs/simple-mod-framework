<script lang="ts">
	import { config, gameInstalls, gui } from "$lib/config.svelte"
	import { getModManifest, reformatModID, getH3GamePath, loc, getV2ModInfo, allMods, getAllOptions, linesToTranslate, checkModUpdate, updateModList } from "$lib/mods.svelte"
	import { SortableList } from "@jhubbardsf/svelte-sortablejs"
	import { mkdir, exists, readDir, remove, writeTextFile, readTextFile } from "@tauri-apps/plugin-fs"
	import { join, localDataDir } from "@tauri-apps/api/path"
	import { open } from "@tauri-apps/plugin-dialog"
	import type { DeploySummary, Manifest } from "$lib/bindings"
	import { commands, events, type Config } from "$lib/bindings"
	import Ajv from "ajv/dist/2020"
	import { listen, type UnlistenFn } from "@tauri-apps/api/event"
	import { fade } from "svelte/transition"
	import * as m from "$lib/paraglide/messages"
	import { onDestroy } from "svelte"
	import md5 from "md5"
	import isEqual from "lodash.isequal"
	import { watch } from "runed"
	import { page } from "$app/state"
	import { Masonry } from "svelte-bricks"
	import { open as shellOpen } from "@tauri-apps/plugin-shell"
	import { getLocale } from "$lib/paraglide/runtime"

	const validateManifest = (async () => new Ajv({ validateFormats: false }).compile<Manifest>((await commands.rsGetManifestSchema()) as unknown as any))()

	let errorDialog: any = $state()
	let errorMessage = $state("")

	let rpkgModNameDialog: any = $state()
	let rpkgModName = $state("")
	let rpkgPath = ""

	let validationDialog: any = $state()
	let validationMessage = $state("")

	let upgradeErrorDialog: any = $state()
	let upgradeErrorMessage = $state("")

	let addingModDialog: any = $state()
	let modUpgrading = $state(false)
	let addingModProgressText = $state("")

	let rpkgConfirmDialog: any = $state()

	async function addMod(file: string) {
		modUpgrading = false
		addingModDialog.show()

		if (file.endsWith(".rpkg")) {
			rpkgPath = file
			addingModDialog.hide()
			rpkgConfirmDialog.show()
		} else if (file.endsWith(".zip") || file.endsWith(".7z")) {
			try {
				if (await exists("extraction")) {
					await remove("extraction", { recursive: true })
				}
				if (await exists("extraction-2")) {
					await remove("extraction-2", { recursive: true })
				}

				await commands.rsExtractArchive(file, "extraction")
			} catch (e) {
				addingModDialog.hide()
				errorMessage = `Failed to extract mod archive:\n${String(e)}`
				errorDialog.show()
				return
			}

			const rpkg = await findRPKG("extraction")

			if (rpkg) {
				rpkgPath = rpkg
				addingModDialog.hide()
				rpkgConfirmDialog.show()
			} else {
				const files = await readDir("extraction")
				if (files.length === 1 && files[0].isDirectory) {
					// Legacy framework mod
					try {
						await mkdir("extraction-2")
						await commands.rsCopyFolder(await join("extraction", files[0].name), "extraction-2")
						await remove("extraction", { recursive: true })
					} catch (e) {
						addingModDialog.hide()
						errorMessage = `Failed to prepare mod for upgrade:\n${String(e)}`
						errorDialog.show()
						return
					}

					try {
						modUpgrading = true

						const modsInfo = await getV2ModInfo()

						await commands.rsUpgradeMod(await getH3GamePath(config), modsInfo, "extraction-2")
					} catch (e) {
						await remove("extraction-2", { recursive: true })
						upgradeErrorMessage = String(e)
						if (config.developerMode) {
							if (upgradeErrorMessage.includes("invalid length")) {
								upgradeErrorMessage +=
									'\n\nMost likely, an invalid path or RuntimeID has been provided. For example, a factory like `"factory": "some_string"` is invalid, as it is neither a hash (00123456789ABCDE) or path ([assembly:/something.something].pc_something). Check that you haven\'t accidentally made a typo, such as missing a character of a hash or missing the opening bracket of a path.'
							}
							upgradeErrorMessage += "\n\nIf this is your own mod, you may want to consult the documentation at https://simple-mod-framework.gitbook.io/docs."
						}
						addingModDialog.hide()
						upgradeErrorDialog.show()
						return
					}

					try {
						const validation = await commands.rsValidateModFolder("extraction-2", true)

						if (validation.result === "pass") {
							await finaliseModInstall("extraction-2")
						} else {
							addingModDialog.hide()
							await remove("extraction-2", { recursive: true })
							validationMessage = `Mod failed validation after automatic upgrade:\n${validation.message}`
							if (config.developerMode) {
								validationMessage += "\n\nIf this is your own mod, you may want to consult the documentation at https://simple-mod-framework.gitbook.io/docs."
							}
							validationDialog.show()
						}
					} catch (e) {
						addingModDialog.hide()
						await remove("extraction-2", { recursive: true })
						validationMessage = `Mod couldn't be validated after automatic upgrade:\n${String(e)}`
						if (config.developerMode) {
							validationMessage += "\n\nIf this is your own mod, you may want to consult the documentation at https://simple-mod-framework.gitbook.io/docs."
						}
						validationDialog.show()
					}
				} else {
					// Modern framework mod
					try {
						const validation = await commands.rsValidateModFolder("extraction", false)

						if (validation.result === "pass") {
							await finaliseModInstall("extraction")
						} else {
							addingModDialog.hide()
							await remove("extraction", { recursive: true })
							validationMessage = validation.message
							validationDialog.show()
						}
					} catch (e) {
						addingModDialog.hide()
						await remove("extraction", { recursive: true })
						validationMessage = `Mod couldn't be validated:\n${String(e)}`
						if (config.developerMode) {
							validationMessage += "\n\nIf this is your own mod, you may want to consult the documentation at https://simple-mod-framework.gitbook.io/docs."
						}
						validationDialog.show()
					}
				}
			}
		} else {
			addingModDialog.hide()
			errorMessage = "This isn't a valid mod file. Select a .zip, .7z, or .rpkg file and try again."
			errorDialog.show()
		}
	}

	async function finaliseModInstall(modFolder: string) {
		try {
			addingModProgressText = "Copying mod files"

			const manifest = JSON.parse(await readTextFile(await join(modFolder, "manifest.json")))

			if (await exists(await join("Mods", manifest.id))) {
				await remove(await join("Mods", manifest.id), { recursive: true })
			}

			await updateModList()

			await commands.rsCopyFolder(modFolder, await join("Mods", manifest.id))
			gui(config).knownMods = [...gui(config).knownMods, manifest.id]

			await remove(modFolder, { recursive: true })

			await updateModList()
			addingModDialog.hide()

			void checkModUpdate(manifest.id)
		} catch (e) {
			addingModDialog.hide()
			errorMessage = `Failed to finalise mod installation:\n${String(e)}`
			errorDialog.show()
		}
	}

	async function continueRPKGModInstallation() {
		try {
			addingModDialog.show()

			const id = reformatModID(
				`RPKGMod.${rpkgModName
					.split("")
					.filter((a) => /[a-zA-Z ]/.test(a))
					.join("")
					.replaceAll(" ", "-")}`
			)

			await mkdir(await join("Mods", id))

			await writeTextFile(
				await join("Mods", id, "manifest.json"),
				JSON.stringify({
					id,
					name: rpkgModName,
					authors: ["Unknown"],
					description: "An RPKG mod converted to work with the Simple Mod Framework.",
					url: null,
					version: "1.0.0",
					frameworkVersion: await commands.rsGetFrameworkVersion(),
					conditions: {
						supportedGames: ["h1", "h2", "h3", "fl"]
					},
					data: {
						contentFolders: ["content"]
					}
				} satisfies Manifest)
			)

			await mkdir(await join("Mods", id, "content"))

			if (!config.gamePath) {
				addingModDialog.hide()
				errorMessage = "No game has been selected - select one and try again."
				errorDialog.show()
				return
			}

			await commands.rsExtractRpkg(config.gamePath, rpkgPath, await join("Mods", id, "content"))

			gui(config).knownMods = [...gui(config).knownMods, id]

			addingModDialog.hide()
		} catch (e) {
			addingModDialog.hide()
			errorMessage = `Failed to install RPKG mod:\n${String(e)}`
			errorDialog.show()
			return
		}
	}

	async function findRPKG(path: string): Promise<string | null> {
		const files = await readDir(path)
		for (const file of files) {
			if (file.name && file.name.endsWith(".rpkg")) {
				return await join(path, file.name)
			}

			if (file.isDirectory) {
				const found = await findRPKG(await join(path, file.name))
				if (found) {
					return found
				}
			}
		}

		return null
	}

	const unlisteners: UnlistenFn[] = []

	onDestroy(() => {
		for (const unlisten of unlisteners) {
			unlisten()
		}
	})

	let incorrectlyInstalledModDialog: any = $state()

	let doneInitialCheck = $state(false)
	$effect(() => {
		if (!doneInitialCheck && !config["PLACEHOLDER"]) {
			doneInitialCheck = true
			;(async () => {
				unlisteners.push(
					await listen("tauri://drag-drop", (event) => {
						showDropHint = false

						addMod((event.payload as { paths: string[] }).paths[0])
					})
				)

				unlisteners.push(
					await listen("tauri://drag-enter", () => {
						showDropHint = true
					})
				)

				unlisteners.push(
					await listen("tauri://drag-leave", () => {
						showDropHint = false
					})
				)

				unlisteners.push(
					await events.modUpgradeProgress.listen(({ payload }) => {
						addingModProgressText = payload
					})
				)

				for (const [idx, knownMod] of gui(config).knownMods.entries().toArray().reverse()) {
					if (!allMods.includes(knownMod)) {
						gui(config).knownMods.splice(idx, 1)
					}
				}

				for (const mod of allMods) {
					if (typeof gui(config)?.knownMods === "undefined") {
						// In case the user has so badly screwed up their config that there is nothing to check
						return
					}

					if (!gui(config).knownMods.includes(mod) && (await exists(await join("Mods", mod)))) {
						const modValid = await commands.rsValidateModFolder(await join("Mods", mod), true).then((a) => a.result === "pass")
						if (modValid && config.developerMode && (await commands.rsIsGitRepo(await join("Mods", mod)))) {
							gui(config).knownMods = [...gui(config).knownMods, mod]
						} else {
							await mkdir(await join("Mods-invalid", mod), { recursive: true })
							await commands.rsMoveFolder(await join("Mods", mod), await join("Mods-invalid", mod))
							incorrectlyInstalledModDialog.show()
						}
					}
				}

				const query = page.url.searchParams.get("addAndDeleteFile")
				if (typeof query === "string") {
					addMod(query).then(() => remove(query))
				}
			})()
		}
	})

	let disabledModsFilter = $state("")
	let enabledModsFilter = $state("")

	let showDropHint = $state(false)

	async function needRedeploy(config: Config) {
		if (config.gamePath) {
			const summaryPath = await join(await localDataDir(), "Simple Mod Framework", "deployments", md5(await commands.rsCanonicalizePath(config.gamePath)), "summary.json")

			if (await exists(summaryPath)) {
				const summary = JSON.parse(await readTextFile(summaryPath)) as DeploySummary
				if (!isEqual(config.deployOrder, summary.config.deployOrder)) return true
				if (!isEqual(Object.fromEntries((await Promise.all(config.deployOrder.map((a) => getModManifest(a)))).map((a) => [a.id, a.version])), summary.modVersions)) return true
				if (!isEqual(Object.fromEntries(config.deployOrder.map((a) => [a, config.modOptions[a]])), Object.fromEntries(config.deployOrder.map((a) => [a, summary.config.modOptions[a]]))))
					return true
				if (summary.game.hash !== (await commands.rsDetectGame(config.gamePath).then((a) => a?.hash))) return true
			} else {
				return true
			}
		}

		return false
	}

	let needToRedeploy = $state(false)
	watch(
		() => $state.snapshot(config),
		() => void needRedeploy(config).then((res) => (needToRedeploy = res))
	)
</script>

<sl-dialog label={m.ErrorDialog()} bind:this={errorDialog}>
	<pre><code>{errorMessage}</code></pre>
</sl-dialog>

<sl-dialog label={m.ModName()} bind:this={rpkgModNameDialog}>
	<sl-input label={m.EnterModName()} value={rpkgModName} oninput={(evt) => (rpkgModName = evt.target.value)}></sl-input>
	<br />
	<sl-button
		variant="primary"
		disabled={rpkgModName.trim().length === 0}
		onclick={async () => {
			rpkgModNameDialog.hide()
			await continueRPKGModInstallation()
		}}>{m.ContinueButton()}</sl-button
	>
</sl-dialog>

<sl-dialog label={m.InvalidMod()} bind:this={validationDialog}>
	{m.InvalidModDesc()}
	<pre class="mt-2"><code>{validationMessage}</code></pre>
</sl-dialog>

<sl-dialog label={m.CouldntUpgradeMod()} bind:this={upgradeErrorDialog}>
	{m.CouldntUpgradeModDesc()}
	<pre class="mt-2"><code>{upgradeErrorMessage}</code></pre>
</sl-dialog>

<sl-dialog label={m.AddingMod()} bind:this={addingModDialog} class="noClose" onsl-request-close={(e) => e.preventDefault()}>
	<p>{modUpgrading ? m.ModAddUpgradeInProgress() : m.ModAddExtractionInProgress()}</p>
	{#if addingModProgressText}
		<p class="mt-2 text-neutral-300 break-all">{addingModProgressText}</p>
	{/if}
</sl-dialog>

<sl-dialog label={m.ImproperInstalledMod()} bind:this={incorrectlyInstalledModDialog}>
	{config.developerMode ? m.ImproperInstalledModDescDev() : m.ImproperInstalledModDesc()}
</sl-dialog>

<sl-dialog label={m.RpkgMod()} bind:this={rpkgConfirmDialog}>
	<p>{m.RpkgModDesc()}</p>
	<div slot="footer">
		<sl-button
			variant="primary"
			onclick={() => {
				rpkgConfirmDialog.hide()
				rpkgModNameDialog.show()
			}}>{m.ContinueButton()}</sl-button
		>
		<sl-button variant="default" onclick={() => rpkgConfirmDialog.hide()}>{m.CancelButton()}</sl-button>
	</div>
</sl-dialog>

<div class="grid grid-cols-2 gap-4">
	<div>
		<h1 class="text-4xl 2xl:text-5xl font-bold mb-2">{m.AvailableMods()}</h1>
		<div class="flex flex-row flex-wrap gap-2">
			<sl-button
				variant="primary"
				onclick={async () => {
					const path = await open({
						title: "Select the mod file",
						filters: [
							{
								name: "Mod files",
								extensions: ["rpkg", "zip", "7z"]
							}
						]
					})

					if (typeof path === "string") {
						addMod(path)
					}
				}}>{m.AddModButton()}</sl-button
			>
			<sl-input placeholder={m.FilterAvailableMods()} value={disabledModsFilter} oninput={(evt) => (disabledModsFilter = evt.target.value)}>
				<sl-icon name="funnel" slot="prefix"></sl-icon>
			</sl-input>
		</div>
		<div class="mt-4 pr-4">
			{#await config.gamePath ? commands
						.rsDetectGame(config.gamePath)
						.then((a) => (a ? [a.version, a.platform] : null))
						.catch(() => null) : null then selectedGame}
				{#await Promise.all(allMods.map((a) => getModManifest(a))) then manifests}
					<Masonry
						style="justify-content: start"
						items={[
							...manifests
								.filter((a) => !config.deployOrder.includes(a.id))
								.filter((a) => (disabledModsFilter ? (loc(a.name) + loc(a.description)).toLowerCase().includes(disabledModsFilter.toLowerCase()) : true))
								.sort((a, b) => {
									const aSupported = selectedGame && !(a.conditions?.supportedGames?.includes(selectedGame[0]) || a.conditions?.supportedGames?.includes(selectedGame.join("-")))
									const bSupported = selectedGame && !(b.conditions?.supportedGames?.includes(selectedGame[0]) || b.conditions?.supportedGames?.includes(selectedGame.join("-")))
									if (aSupported !== bSupported) return aSupported ? 1 : -1
									return loc(a.name).localeCompare(loc(b.name))
								}),
							null
						] as const}
						gap={15}
						getId={(a) => a?.id || "dummy"}
						virtualize
						height="calc(100vh - 15rem)"
						getEstimatedHeight={() => 240}
						order="row-first"
					>
						{#snippet children({ item: manifest })}
							{#if manifest}
								{@const unsupportedGame =
									selectedGame && !(manifest.conditions?.supportedGames?.includes(selectedGame[0]) || manifest.conditions?.supportedGames?.includes(selectedGame.join("-")))}
								<sl-card class="w-full" class:opacity-50={unsupportedGame}>
									<div slot="header">
										<h2 class="text-xl font-bold">{loc(manifest.name)} <span class="font-light">{manifest.version}</span></h2>
										<div class="text-sm">{manifest.authors.join(", ")}</div>
									</div>
									<div class="text-[0.95rem] 2xl:text-base">{loc(manifest.description)}</div>
									{#if manifest.url === null}
										<div class="mt-4 text-[0.95rem] 2xl:text-base">
											<div class="text-yellow-400 font-semibold">{m.CannotCheckModUpdates()}</div>
											<div class="text-neutral-300">{m.CannotCheckModUpdatesDesc()}</div>
										</div>
									{/if}
									{#if unsupportedGame}
										<div class="mt-4 text-[0.95rem] 2xl:text-base">
											<div class="text-neutral-400 font-semibold"
												>{m.OnlySupports({
													supported:
														(manifest.conditions?.supportedGames || [])
															.map((a) => {
																let game = { h1: "HITMAN™", h2: "HITMAN 2", h3: "HITMAN 3", fl: "007 First Light" }[a.split("-")[0]]
																if (a.split("-").length === 2) {
																	game += ` (${{ steam: "Steam", epic: "Epic", microsoft: "Microsoft", gog: "GOG" }[a.split("-")[1]]})`
																}
																return game
															})
															.join(", ") || "N/A"
												})}</div
											>
											<div class="text-neutral-300">{m.ModIncompatibleWithGame()}</div>
										</div>
									{/if}
									<div slot="footer" class="flex flex-wrap gap-2">
										{#await validateManifest then validateManifest}
											{#if validateManifest(manifest)}
												<sl-button variant="primary" onclick={() => config.deployOrder.push(manifest.id)}>{m.EnableButton()}</sl-button>
											{:else}
												<sl-button variant="danger" disabled title={m.InvalidModButtonDesc()}>{m.InvalidModButton()}</sl-button>
											{/if}
										{/await}
										<sl-button
											variant="danger"
											onclick={async () => {
												await remove(await join("Mods", manifest.id), { recursive: true })
											}}>{m.DeleteButton()}</sl-button
										>
										<div class="flex-grow"></div>
										{#if linesToTranslate(manifest, getLocale()).length}
											<sl-tooltip content={m.HelpTranslateMod()}>
												<sl-button circle variant="success" href="/translate-mod?mod={manifest.id}">
													<sl-icon name="translate" label={m.HelpTranslateMod()}></sl-icon>
												</sl-button>
											</sl-tooltip>
										{/if}
										{#if manifest.links?.info}
											<sl-tooltip content={m.InfoLinkDesc()}>
												<sl-button circle variant="primary" href="#" onclick={() => shellOpen(manifest.links?.info || "")}>
													<sl-icon name="info-lg" label={m.InfoLinkDesc()}></sl-icon>
												</sl-button>
											</sl-tooltip>
										{/if}
										{#if manifest.links?.issues}
											<sl-tooltip content={m.IssuesLinkDesc()}>
												<sl-button circle variant="primary" href="#" onclick={() => shellOpen(manifest.links?.issues || "")}>
													<sl-icon name="bug" label={m.IssuesLinkDesc()}></sl-icon>
												</sl-button>
											</sl-tooltip>
										{/if}
										{#if manifest.links?.support}
											<sl-tooltip content={m.SupportLinkDesc()}>
												<sl-button circle variant="primary" href="#" onclick={() => shellOpen(manifest.links?.support || "")}>
													<sl-icon name="envelope-paper-heart" label={m.SupportLinkDesc()}></sl-icon>
												</sl-button>
											</sl-tooltip>
										{/if}
										{#if manifest.url}
											<sl-tooltip content={m.HomeLinkDesc()}>
												<sl-button circle variant="primary" href="#" onclick={() => shellOpen(manifest.url || "")}>
													<sl-icon name="house-door" label={m.HomeLinkDesc()}></sl-icon>
												</sl-button>
											</sl-tooltip>
										{/if}
									</div>
								</sl-card>
							{:else}
								<div class="h-96"></div>
							{/if}
						{/snippet}
					</Masonry>
				{:catch e}
					<p>{m.ErrorGettingMods()}</p>
					<pre><code>{String(e)}</code></pre>
				{/await}
			{:catch e}
				<p>{m.ErrorGettingMods()}</p>
				<pre><code>{String(e)}</code></pre>
			{/await}
		</div>
	</div>
	<div>
		<h1 class="text-4xl 2xl:text-5xl font-bold mb-2">{m.EnabledMods()}</h1>
		<div class="flex flex-row flex-wrap gap-2">
			<sl-button variant={needToRedeploy ? "success" : "primary"} href={config.gamePath && "/deploy"} disabled={!config.gamePath}>{m.ApplyModsButton()}</sl-button>
			{#await gameInstalls then gameInstalls}
				<sl-select
					class="flex-grow"
					placeholder={m.GameInstall()}
					value={config.gamePath
						? gameInstalls.some((a) => a.path === config.gamePath)
							? gameInstalls.findIndex((a) => a.path === config.gamePath).toString()
							: `custom-${btoa(config.gamePath)}`
						: "none"}
					onsl-change={(e) => {
						if (e.target.value === "none") {
							config.gamePath = null
						} else if (e.target.value.startsWith("custom-")) {
							config.gamePath = atob(e.target.value.replace("custom-", ""))
						} else {
							config.gamePath = gameInstalls[parseInt(e.target.value)].path
						}
					}}
				>
					<sl-option value="none">{m.NoGameSelected()}</sl-option>
					{#each gameInstalls as install, i}
						<sl-option value={i} class="break-all">{install.path}</sl-option>
					{/each}
					{#if config.gamePath && !gameInstalls.some((a) => a.path === config.gamePath)}
						<sl-option value={`custom-${btoa(config.gamePath)}`} class="break-all">{config.gamePath}</sl-option>
					{/if}
				</sl-select>
			{:catch e}
				{e}
			{/await}
			<sl-input placeholder={m.FilterEnabledMods()} value={enabledModsFilter} oninput={(evt) => (enabledModsFilter = evt.target.value)}>
				<sl-icon name="funnel" slot="prefix"></sl-icon>
			</sl-input>
		</div>
		<SortableList
			class="mt-4 h-[calc(100vh-15rem)] overflow-y-auto pr-4"
			animation={150}
			forceFallback
			fallbackTolerance={10}
			onEnd={(evt) => {
				if (typeof evt.newIndex !== "undefined" && typeof evt.oldIndex !== "undefined") {
					config.deployOrder.splice(evt.newIndex, 0, config.deployOrder.splice(evt.oldIndex, 1)[0])
				}
			}}
		>
			{#each config.deployOrder as mod}
				{#await getModManifest(mod) then manifest}
					<sl-card
						class="mb-2 w-full cursor-grab select-none relative can-darken"
						class:darkened={enabledModsFilter && !(loc(manifest.name) + loc(manifest.description)).toLowerCase().includes(enabledModsFilter.toLowerCase())}
					>
						<div class="-ml-2 flex gap-4 items-center">
							<sl-icon name="grip-vertical" class="flex-shrink-0 text-2xl text-neutral-600"></sl-icon>
							<div class="flex-grow flex flex-wrap 2xl:flex-nowrap gap-4 items-center">
								<div class="flex-grow w-min">
									<h2 class="text-xl font-bold">{loc(manifest.name)} <span class="font-light">{manifest.version}</span></h2>
									<p class="text-sm">{loc(manifest.description)}</p>
								</div>
								<div class="flex gap-2 items-center">
									{#if manifest.links?.info}
										<sl-tooltip content={m.InfoLinkDesc()}>
											<sl-button circle variant="primary" href="#" onclick={() => shellOpen(manifest.links?.info || "")}>
												<sl-icon name="info-lg" label={m.InfoLinkDesc()}></sl-icon>
											</sl-button>
										</sl-tooltip>
									{/if}
									{#if manifest.links?.issues}
										<sl-tooltip content={m.IssuesLinkDesc()}>
											<sl-button circle variant="primary" href="#" onclick={() => shellOpen(manifest.links?.issues || "")}>
												<sl-icon name="bug" label={m.IssuesLinkDesc()}></sl-icon>
											</sl-button>
										</sl-tooltip>
									{/if}
									{#if manifest.links?.support}
										<sl-tooltip content={m.SupportLinkDesc()}>
											<sl-button circle variant="primary" href="#" onclick={() => shellOpen(manifest.links?.support || "")}>
												<sl-icon name="envelope-paper-heart" label={m.SupportLinkDesc()}></sl-icon>
											</sl-button>
										</sl-tooltip>
									{/if}
									{#if linesToTranslate(manifest, getLocale()).length}
										<sl-tooltip content={m.HelpTranslateMod()}>
											<sl-button circle variant="primary" href="/translate-mod?mod={mod}">
												<sl-icon name="translate" label={m.HelpTranslateMod()}></sl-icon>
											</sl-button>
										</sl-tooltip>
									{/if}
									{#if manifest.options?.filter((a) => a.type !== "conditional").length}
										<sl-tooltip content={m.SettingsButton()}>
											<sl-button
												circle
												variant={!isEqual(getAllOptions(manifest.options), gui(config).knownModOptions[mod]) ? "success" : "primary"}
												href="/mod-options?mod={mod}"
											>
												<sl-icon name="gear" label={m.SettingsButton()}></sl-icon>
											</sl-button>
										</sl-tooltip>
									{/if}
									<sl-tooltip content={m.DisableButton()}>
										<sl-button circle variant="danger" onclick={() => (config.deployOrder = config.deployOrder.filter((a) => a !== mod))}>
											<sl-icon name="x-lg" label={m.DisableButton()}></sl-icon>
										</sl-button>
									</sl-tooltip>
								</div>
							</div>
						</div>
					</sl-card>
				{/await}
			{/each}
		</SortableList>
	</div>
</div>

{#if showDropHint}
	<div transition:fade={{ duration: 100 }} class="w-screen h-screen absolute top-0 left-0 bg-black/90 flex justify-center items-center">
		<h1 class="text-4xl 2xl:text-5xl font-bold">{m.DropHint()}</h1>
	</div>
{/if}

<style>
	.can-darken::after {
		content: "";
		position: absolute;
		inset: 0;
		background: black;
		opacity: 0;
		border-radius: 4px;
		transition: opacity 250ms;
		pointer-events: none;
	}

	.can-darken.darkened::after {
		opacity: 0.25;
	}
</style>
