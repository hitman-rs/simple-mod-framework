import type { Manifest, ModInfo, ModOption, UIText } from "./bindings"
import { readDir, readTextFile, watch, exists } from "@tauri-apps/plugin-fs"
import { join, sep } from "@tauri-apps/api/path"
import { commands, type Config } from "./bindings"
import { config, gameInstalls } from "./config.svelte"
import { getLocale, type locales } from "./paraglide/runtime"
import { fetch } from "@tauri-apps/plugin-http"
import isEqual from "lodash.isequal"
import modUpdateData from "./mod-update-data.svelte"
import { versionCache } from "./ephemeral.svelte"
import { compare } from "semver"

export const allMods: string[] = $state([])
let pendingModListUpdate: Promise<void> | null = null
const modManifests: Record<string, Manifest> = $state({})

export async function updateModList() {
	const newMods = (await readDir("Mods"))
		.map((a) => a.name)
		.filter((a) => a && !a.startsWith(".") && !["DO NOT TOUCH THIS FOLDER", "USE THE ADD A MOD BUTTON TO ADD MODS", "desktop.ini"].includes(a)) as string[]

	for (const mod of (allMods || []).filter((a) => !newMods.includes(a))) {
		delete modManifests[mod]
		allMods.splice(allMods.indexOf(mod), 1)
	}

	for (const mod of newMods.filter((a) => !(allMods || []).includes(a))) {
		allMods.push(mod)
	}

	updateWatch()
}

pendingModListUpdate = updateModList().then(() => {
	pendingModListUpdate = null
})

const unwatch = { run: () => {} }

updateWatch()

function updateWatch() {
	void readDir("Mods").then(async (mods) => {
		const newUnwatch = await watch(
			["Mods", ...mods.filter((a) => a.isDirectory).map((a) => `Mods${sep()}${a.name}`), ...mods.filter((a) => a.isDirectory).map((a) => `Mods${sep()}${a.name}${sep()}manifest.json`)],
			(e) => {
				if (typeof e.type === "string" || Object.hasOwn(e.type, "create") || Object.hasOwn(e.type, "modify") || Object.hasOwn(e.type, "remove")) {
					for (const path of e.paths) {
						if (path.endsWith("manifest.json")) {
							const modId = path.match(/[\\/]Mods[\\/]([^\\/]+)[\\/]manifest\.json/)?.[1]
							if (modId && modManifests[modId]) {
								void exists(path).then(async (exists) => {
									if (exists) {
										try {
											if (modManifests[modId]) {
												const manifest = JSON.parse(await readTextFile(path))
												if (manifest.id !== modId) {
													throw new Error(`Mod ID ${manifest.id} in manifest.json does not match expected ID ${modId}`)
												}
												modManifests[modId] = manifest
											}
										} catch (e) {
											console.error(`Couldn't read manifest.json for ${modId}`, e)
										}
									}
								})
							}
						} else {
							if (path.match(/[\\/]Mods[\\/][^\\/]+[\\/]?/)) {
								pendingModListUpdate = updateModList().then(() => {
									pendingModListUpdate = null
								})
							}
						}
					}
				}
			},
			{ delayMs: 800 }
		)

		unwatch.run()
		unwatch.run = newUnwatch
	})
}

/** Get the list of all installed mods, ensuring it is up-to-date. */
export async function getAllMods() {
	if (pendingModListUpdate) await pendingModListUpdate
	return allMods
}

export async function getModManifest(id: string): Promise<Manifest> {
	if (id === "Managed by SMF, do not touch") {
		throw new Error("You cannot copy SMFv2 mods into SMFv3. Reinstall the framework and this time do not touch the Mods folder. Use the Add a Mod button to add mods")
	}

	if (!modManifests[id]) {
		try {
			modManifests[id] = JSON.parse(await readTextFile(await join("Mods", id, "manifest.json")))
		} catch (e) {
			if (!(await exists(await join("Mods", id)))) {
				throw new Error(`${id} is not installed`)
			}

			if (!(await exists(await join("Mods", id, "manifest.json")))) {
				throw new Error(`${id} was not installed correctly, remove it and use the Add a Mod button`)
			}

			throw new Error(`Couldn't read manifest.json for ${id}: ${e}`)
		}
	}

	if (modManifests[id].id !== id) {
		throw new Error(`Mod ID ${modManifests[id].id} in manifest.json does not match expected ID ${id}`)
	}

	return modManifests[id]
}

export function reformatModID(id: string) {
	return id
		.replaceAll(/(?:_|-)([a-z])/g, (_, x) => x.toUpperCase())
		.replaceAll(/_|-/g, "")
		.replaceAll(/\.([a-z])/g, (_, x) => `.${x.toUpperCase()}`)
}

export async function getH3GamePath(config: Config) {
	const installs = await gameInstalls

	if (config.gamePath && (await exists(await join(config.gamePath, "HITMAN3.exe")))) {
		return config.gamePath
	} else {
		const found = installs.find((a) => a.version === "h3")?.path
		if (!found) throw new Error("Couldn't find any version of HITMAN 3 to use")
		return found
	}
}

/** Localise a manifest UIText to the specified, or otherwise currently active, UI locale for display. */
export function loc(text: UIText, locale?: string): string {
	if (typeof text === "string") {
		return text
	} else {
		const localised: Partial<Record<(typeof locales)[number], string | null>> = {
			en: text.english,
			fr: text.french,
			it: text.italian,
			de: text.german,
			es: text.spanish,
			"es-MX": text.spanishMexico || text.spanish, // Fallback es-MX to es
			"pt-BR": text.portugueseBrazil,
			tr: text.turkish,
			pl: text.polish,
			ru: text.russian,
			"zh-Hans": text.chineseSimplified,
			"zh-Hant": text.chineseTraditional,
			ja: text.japanese,
			ko: text.korean,
			uk: text.ukrainian
		}

		const lang = locale || getLocale()
		if (typeof localised[lang] !== "undefined" && localised[lang] !== null) return localised[lang]

		// Otherwise return first specified in game order
		for (const lang of ["en", "fr", "it", "de", "es", "ru", "es-MX", "pt-BR", "pl", "zh-Hans", "ja", "zh-Hant", "ko", "tr", "uk"] as const) {
			if (localised[lang]) return localised[lang]
		}

		throw new Error("No localisation specified")
	}
}

let v2Mods: Record<string, ModInfo> | null = null

export async function getV2ModInfo() {
	if (v2Mods !== null) {
		return v2Mods
	} else {
		try {
			v2Mods = await (await fetch("https://hitman-resources.atampy25.workers.dev/smf-api/v2-mods")).json()
			return v2Mods!
		} catch (e) {
			throw new Error(`Failed to fetch mod info, check your internet connection: ${e}`)
		}
	}
}

const conditionCachedConfig = {
	config: {} as Config,
	enabledMods: {} as Record<string, string>,
	install: null as { version: string; platform: string } | null
}
let conditionCache: Record<string, Promise<boolean>> = {}

export async function evaluateCondition(mod: string, condition: string, enabledMods: Record<string, string>, install: { version: string; platform: string } | null, config: Config) {
	if (!isEqual(config, conditionCachedConfig.config) || !isEqual(enabledMods, conditionCachedConfig.enabledMods) || !isEqual(install, conditionCachedConfig.install)) {
		conditionCachedConfig.config = JSON.parse(JSON.stringify(config))
		conditionCachedConfig.enabledMods = JSON.parse(JSON.stringify(enabledMods))
		conditionCachedConfig.install = install
		conditionCache = {}
	}

	const cached = conditionCache[`${mod}:${condition}`]
	if (cached !== undefined) {
		return await cached
	}

	const evaluated = commands.rsEvaluateCondition(mod, condition, enabledMods, install ? `${install.version}-${install.platform}` : "h3-epic", config)
	conditionCache[`${mod}:${condition}`] = evaluated
	return await evaluated
}

export function getAllOptions(opts: ModOption[]) {
	return opts.flatMap((opt) => (opt.type === "optionGroup" ? [opt.id, ...getAllOptions(opt.options)] : [opt.id]))
}

export const localeSmf = {
	en: "english",
	fr: "french",
	it: "italian",
	de: "german",
	es: "spanish",
	"es-MX": "spanishMexico",
	"pt-BR": "portugueseBrazil",
	tr: "turkish",
	pl: "polish",
	ru: "russian",
	"zh-Hans": "chineseSimplified",
	"zh-Hant": "chineseTraditional",
	ja: "japanese",
	ko: "korean",
	uk: "ukrainian"
} as const

export function linesToTranslate(manifest: Manifest, locale: (typeof locales)[number]): string[] {
	const lines: string[] = []
	const consider = (path: string, line: UIText) => {
		if (typeof line === "string") {
			if (locale !== "en") {
				lines.push(path)
			}
		} else {
			if (typeof line[localeSmf[locale]] === "undefined") {
				lines.push(path)
			}
		}
	}

	consider("/name", manifest.name)
	consider("/description", manifest.description)

	manifest.conditions?.requiredConditions?.forEach((cond, i) => {
		consider(`/conditions/requiredConditions/${i}/explanation`, cond.explanation)
	})

	manifest.conditions?.incompatibleConditions?.forEach((cond, i) => {
		consider(`/conditions/incompatibleConditions/${i}/explanation`, cond.explanation)
	})

	manifest.presets?.forEach((preset, i) => {
		consider(`/presets/${i}/name`, preset.name)
		if (preset.description) consider(`/presets/${i}/description`, preset.description)
	})

	for (const [key, loc] of Object.entries(manifest.data?.localisation || {})) {
		consider(`/data/localisation/${key}`, loc)
	}

	const recurseOptions = (opts: ModOption[], path: string) => {
		opts.forEach((opt, i) => {
			if ("name" in opt) consider(`${path}/${i}/name`, opt.name)
			if ("description" in opt && opt.description) consider(`${path}/${i}/description`, opt.description)
			if ("conditions" in opt) {
				opt.conditions?.requiredConditions?.forEach((cond, j) => {
					consider(`${path}/${i}/conditions/requiredConditions/${j}/explanation`, cond.explanation)
				})

				opt.conditions?.incompatibleConditions?.forEach((cond, j) => {
					consider(`${path}/${i}/conditions/incompatibleConditions/${j}/explanation`, cond.explanation)
				})
			}
			if ("data" in opt) {
				for (const [key, loc] of Object.entries(opt.data?.localisation || {})) {
					consider(`${path}/${i}/data/localisation/${key}`, loc)
				}
			}
			if (opt.type === "selection") {
				for (const [j, subOption] of opt.options.entries()) {
					consider(`${path}/${i}/options/${j}/name`, subOption.name)
					if (subOption.description) consider(`${path}/${i}/options/${j}/description`, subOption.description)
					if ("conditions" in subOption) {
						subOption.conditions?.requiredConditions?.forEach((cond, k) => {
							consider(`${path}/${i}/options/${j}/conditions/requiredConditions/${k}/explanation`, cond.explanation)
						})
						subOption.conditions?.incompatibleConditions?.forEach((cond, k) => {
							consider(`${path}/${i}/options/${j}/conditions/incompatibleConditions/${k}/explanation`, cond.explanation)
						})
					}
					if ("data" in subOption) {
						for (const [key, loc] of Object.entries(subOption.data?.localisation || {})) {
							consider(`${path}/${i}/options/${j}/data/localisation/${key}`, loc)
						}
					}
				}
			} else if (opt.type === "optionGroup") {
				if (opt.hiddenDescription) consider(`${path}/${i}/hiddenDescription`, opt.hiddenDescription)
				opt.presets?.forEach((preset, j) => {
					consider(`${path}/${i}/presets/${j}/name`, preset.name)
					if (preset.description) consider(`${path}/${i}/presets/${j}/description`, preset.description)
				})
				recurseOptions(opt.options, `${path}/${i}/options`)
			}
		})
	}

	if (manifest.options) {
		recurseOptions(manifest.options, "/options")
	}

	return lines
}

export async function checkModUpdate(mod: string) {
	try {
		const manifest = await getModManifest(mod)

		modUpdateData.modBeingChecked = loc(manifest.name)

		if (manifest.url) {
			const url = new URL(manifest.url)

			if (url.hostname === "nexusmods.com" || url.hostname === "www.nexusmods.com") {
				if (modUpdateData.nexusRateLimit && !config.onlineServices) {
					modUpdateData.updates[manifest.id] = { type: "skipped", modName: loc(manifest.name) }
					modUpdateData.modBeingChecked = null
					return
				}

				const version =
					versionCache.versions[manifest.url] ||
					(config.onlineServices
						? await commands.rsGetProxiedModVersion(manifest.url)
						: await new Promise((r) => setTimeout(r, 1050)).then(() =>
								commands.rsGetNexusVersion(
									url.pathname
										.split("/")
										.filter((a) => a !== "")
										.at(-3) || "",
									parseInt(
										url.pathname
											.split("/")
											.filter((a) => a !== "")
											.at(-1) || ""
									)
								)
							))

				versionCache.versions[manifest.url] = version

				if (compare(manifest.version, version) < 0) {
					modUpdateData.updates[manifest.id] = { type: "nexusUpdateAvailable", oldVersion: manifest.version, newVersion: version, modName: loc(manifest.name), url: manifest.url }
				} else if (compare(manifest.version, version) > 0) {
					modUpdateData.updates[manifest.id] = { type: "developmentVersion", version: manifest.version, modName: loc(manifest.name) }
				} else {
					modUpdateData.updates[manifest.id] = { type: "upToDate", modName: loc(manifest.name) }
				}
			} else if (url.hostname === "github.com") {
				if (modUpdateData.githubRateLimit && !config.onlineServices) {
					modUpdateData.updates[manifest.id] = { type: "skipped", modName: loc(manifest.name) }
					modUpdateData.modBeingChecked = null
					return
				}

				const repository = url.pathname
					.split("/")
					.filter((a) => a !== "")
					.slice(-2)
					.join("/")

				const version =
					versionCache.versions[manifest.url] ||
					(config.onlineServices ? await commands.rsGetProxiedModVersion(manifest.url) : await new Promise((r) => setTimeout(r, 1050)).then(() => commands.rsGetGithubVersion(repository)))

				versionCache.versions[manifest.url] = version

				if (compare(manifest.version, version) < 0) {
					modUpdateData.updates[manifest.id] = {
						type: "autoUpdateAvailable",
						oldVersion: manifest.version,
						newVersion: version,
						modName: loc(manifest.name),
						modId: manifest.id,
						changelogIsURL: false,
						downloadURL:
							versionCache.versions[`${manifest.url}#download`] ||
							(versionCache.versions[`${manifest.url}#download`] = await new Promise((r) => setTimeout(r, 1050)).then(() => commands.rsGetGithubDownloadUrl(repository))),
						changelog:
							versionCache.versions[`${manifest.url}#changelog`] ||
							(versionCache.versions[`${manifest.url}#changelog`] = await new Promise((r) => setTimeout(r, 1050)).then(() => commands.rsGetGithubChangelog(manifest.version, repository)))
					}
				} else if (compare(manifest.version, version) > 0) {
					modUpdateData.updates[manifest.id] = { type: "developmentVersion", version: manifest.version, modName: loc(manifest.name) }
				} else {
					modUpdateData.updates[manifest.id] = { type: "upToDate", modName: loc(manifest.name) }
				}
			} else if (url.hostname === "modworkshop.net") {
				const id = parseInt(
					url.pathname
						.split("/")
						.filter((a) => a !== "")
						.at(-1) || ""
				)

				const version = versionCache.versions[manifest.url] || (config.onlineServices ? await commands.rsGetProxiedModVersion(manifest.url) : await commands.rsGetModworkshopVersion(id))

				versionCache.versions[manifest.url] = version

				if (compare(manifest.version, version) < 0) {
					modUpdateData.updates[manifest.id] = {
						type: "autoUpdateAvailable",
						oldVersion: manifest.version,
						newVersion: version,
						modName: loc(manifest.name),
						modId: manifest.id,
						changelogIsURL: true,
						downloadURL: versionCache.versions[`${manifest.url}#download`] || (versionCache.versions[`${manifest.url}#download`] = await commands.rsGetModworkshopDownloadUrl(id)),
						changelog: `https://modworkshop.net/mod/${id}?tab=changelog`
					}
				} else if (compare(manifest.version, version) > 0) {
					modUpdateData.updates[manifest.id] = { type: "developmentVersion", version: manifest.version, modName: loc(manifest.name) }
				} else {
					modUpdateData.updates[manifest.id] = { type: "upToDate", modName: loc(manifest.name) }
				}
			} else {
				modUpdateData.updates[manifest.id] = { type: "upToDate", modName: loc(manifest.name) }
			}
		} else {
			modUpdateData.updates[manifest.id] = { type: "upToDate", modName: loc(manifest.name) }
		}
	} catch (e) {
		console.error("Failed to check for updates for", mod, e)

		const error = String(e)
		if (error.includes("missing field `assets`")) {
			modUpdateData.githubRateLimit = true
			modUpdateData[mod] = { type: "skipped", modName: loc((await getModManifest(mod).catch((_) => ({ name: "" }))).name) }
		} else if (error.includes("<title>Just a moment...</title>")) {
			modUpdateData.nexusRateLimit = true
			modUpdateData[mod] = { type: "skipped", modName: loc((await getModManifest(mod).catch((_) => ({ name: "" }))).name) }
		} else if (error.includes("error code: ")) {
			modUpdateData.updates[mod] = { type: "upToDate", modName: loc((await getModManifest(mod).catch((_) => ({ name: "" }))).name) }
		} else {
			modUpdateData.updates[mod] = {
				type: "failed",
				modName: loc((await getModManifest(mod).catch((_) => ({ name: "" }))).name),
				error: error.includes("Among Us")
					? "The mod's URL is invalid or its version cannot be fetched."
					: error.includes("Invalid version")
						? "The version hosted on the mod's page is invalid. This is a mod issue: contact the mod author to resolve this."
						: error
			}
		}
	}

	modUpdateData.modBeingChecked = null
}
