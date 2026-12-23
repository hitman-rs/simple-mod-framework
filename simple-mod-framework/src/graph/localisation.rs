use std::{str::FromStr, sync::Arc};

use color_eyre::{
	Section,
	eyre::{OptionExt, Result, WrapErr, bail, eyre}
};
use glacier_commons::{
	game::GlacierGame,
	metadata::{LanguageCode, ResourceMetadata, ResourceReference, ResourceType, RuntimeID},
	resource_type, rid
};
use indexmap::IndexMap;
use parking_lot::Mutex;
use relative_path::RelativePath;
use serde::{Deserialize, Serialize};
use serde_json::{Value, from_str, to_string};
use simple_mod_framework_core::{game::GameContext, utils::ResultExt};
use simple_mod_framework_types::{Localisation, ModID, NonEmptyString, VersionPlatform};
use tonytools::{
	match_sweet_resource_type,
	sweet::{
		Rebuilt, SweetContext, SweetResource, SweetWarning,
		clng::CascadingLanguageDependencies,
		ditl::DialogSoundTemplateList,
		dlge::SweetDialogEvent,
		hashlist::{HashKind, SweetHashList, parse_hex},
		is_hmlanguages_json,
		locr::LocalizedTextResource,
		report,
		rtlv::RuntimeLocalizedVideo
	}
};
use velcro::vec;
use xxhash_rust::xxh3::xxh3_64;

use crate::{
	analysis::{ANALYSERS, Analyser},
	diagnostics::{Diagnostic, DiagnosticKind},
	graph::{Attribution, GraphOperation, Operation, RUNE_OPERATIONS, RuneOperation, rune_operation},
	register_operation,
	scripts::JsonValue,
	state::{Mutation, ResourceState, State},
	world::{Diagnostics, Mods, World}
};

type LocrLanguages = IndexMap<LanguageCode, IndexMap<String, String>>;

/// Rebuild a language file. Does not accept HMLanguages JSON.
pub fn rebuild_language_json(cx: &SweetContext, resource_type: ResourceType, data: &JsonValue) -> Result<Rebuilt> {
	let json = to_string(data)?;

	if is_hmlanguages_json(&json)? {
		// Ignore any warnings; if there were any, migrate would've reported them
		let reason = match cx.with_warnings(&|_, _| {}).upgrade_json(resource_type, &json) {
			Err(e) => report(&e),
			Ok(_) => "it wasn't migrated during deployment (e.g. it was provided by a script)".into()
		};

		return Err(eyre!(
			"{resource_type} file uses the deprecated HMLanguages JSON format, which is no longer supported"
		))
		.intentional()
		.note(format!("couldn't be upgraded automatically: {reason}"));
	}

	match_sweet_resource_type!(
		resource_type,
		|R| {
			let resource: R = from_str(&json)
				.wrap_err_with(|| format!("Invalid {resource_type} JSON"))
				.intentional()?;

			cx.rebuild(&resource)
				.wrap_err_with(|| format!("Couldn't rebuild {resource_type} data"))
				.intentional()
		},
		_ => bail!("Unsupported language file type {resource_type}")
	)
}

/// Runs `f` with a context for this game, then reports any Sweet warnings raised as diagnostics
/// against `attribution`. They're reported even if `f` fails, since they can explain the failure.
pub(crate) fn with_sweet_context<R>(
	game: &GameContext,
	world: &impl Diagnostics,
	attribution: &Attribution,
	hash_list: &SweetHashList,
	f: impl FnOnce(&SweetContext) -> Result<R>
) -> Result<R> {
	let warnings = Mutex::new(Vec::new());
	let sink = |id: RuntimeID, w: SweetWarning| {
		if !matches!(w, SweetWarning::DuplicateLine { .. }) {
			warnings.lock().push((id, w));
		}
	};
	let cx = game.sweet_context(hash_list).with_warnings(&sink);

	let result = f(&cx);

	for (resource, w) in warnings.into_inner() {
		world.emit_diagnostic(Diagnostic {
			kind: DiagnosticKind::SweetFileWarning {
				resource,
				message: w.to_string()
			},
			target: attribution.to_diagnostic_target()
		})?;
	}

	result
}

/// Converts LOCR `id` without a hash list (so every key is its hex hash), lets `patch` change
/// its languages, then rebuilds it.
async fn patch_locr(
	state: &State<impl World>,
	attribution: &Attribution,
	id: RuntimeID,
	patch: impl FnOnce(&mut LocrLanguages) -> Result<()>
) -> Result<Vec<Mutation>> {
	log::trace!(target: attribution.source.as_str(), "Acquiring resources");
	let res = state.get_resource(id).await?;

	let hash_list = SweetHashList::default();
	let Rebuilt { file, meta } = with_sweet_context(&state.game, &state.world, attribution, &hash_list, |cx| {
		let mut locr: LocalizedTextResource = cx
			.convert(&res.data, &res.metadata)
			.wrap_err("Couldn't convert LOCR file")?;

		log::trace!(target: attribution.source.as_str(), "Patching localisation");
		patch(&mut locr.languages)?;

		log::trace!(target: attribution.source.as_str(), "Rebuilding");
		cx.rebuild(&locr).wrap_err("Couldn't rebuild LOCR data")
	})?;

	Ok(vec![Mutation::SetResourceValue {
		resource: id,
		value: ResourceState {
			metadata: meta,
			data: file
		}
	}])
}

/// A patch key as a LOCR key: 8-digit hex is already a hash, anything else is a name. Either
/// way it's written the way keys are after converting without a hash list.
fn line_key(key: &str) -> String {
	let hash = parse_hex(key).unwrap_or_else(|| HashKind::Line.hash_name(key));
	format!("{hash:08X}")
}

fn check_and_insert(
	state: &State<impl World>,
	attribution: &Attribution,
	languages: &mut LocrLanguages,
	lang: LanguageCode,
	key: &str,
	value: &str
) -> Result<()> {
	if let Some(lines) = languages.get_mut(&lang) {
		let hash = line_key(key);

		if lang != "xx" && lines.get(&hash).is_some_and(|x| x == value) {
			state.world.emit_diagnostic(Diagnostic {
				kind: DiagnosticKind::LocalisationOverrideSameValue {
					lang: lang.to_string(),
					key: key.to_owned()
				},
				target: attribution.to_diagnostic_target()
			})?;
		}

		lines.insert(hash, value.to_owned());
	}

	Ok(())
}

#[derive(Serialize, Deserialize, Clone, Debug, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct OverwriteLanguageFile {
	#[rune(get, set)]
	pub id: RuntimeID,

	#[rune(get, set)]
	pub resource_type: ResourceType,

	#[rune(get, set)]
	pub data: JsonValue
}

register_operation!(OverwriteLanguageFile);

impl GraphOperation for OverwriteLanguageFile {
	fn get_required(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![]
	}

	fn get_affected(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.id.to_owned()]
	}

	fn get_hash(&self) -> u64 {
		xxh3_64(
			&serde_brief::to_vec_with_config(
				self,
				serde_brief::Config {
					use_indices: true,
					..Default::default()
				}
			)
			.expect("Couldn't serialise operation")
		)
	}

	async fn evaluate(self, attribution: Attribution, state: Arc<State<impl World>>) -> Result<Vec<Mutation>> {
		log::trace!(target: attribution.source.as_str(), "Rebuilding file");

		let Rebuilt { file, meta } =
			with_sweet_context(&state.game, &state.world, &attribution, &state.sweet_hash_list, |cx| {
				rebuild_language_json(cx, self.resource_type, &self.data)
			})?;

		Ok(vec![Mutation::SetResourceValue {
			resource: self.id,
			value: ResourceState {
				metadata: meta,
				data: file
			}
		}])
	}
}

fn analyse_overwrite_language<T: SweetResource>(
	_: &dyn Mods,
	_: &GameContext,
	_: &ModID,
	_: &str,
	_: &RelativePath,
	file_contents: Vec<u8>
) -> Result<Vec<Operation>> {
	let data: Value = serde_json::from_slice(&file_contents)
		.wrap_err("Language file was not valid JSON")
		.intentional()?;

	Ok(vec![
		OverwriteLanguageFile {
			// Sweet files have `id`.
			// HMLanguages files have `hash`; we accept that here to allow `migrate` to auto-upgrade them.
			id: RuntimeID::from_str(
				data.get("id")
					.or_else(|| data.get("hash"))
					.ok_or_eyre("Language file had no id")
					.intentional()?
					.as_str()
					.ok_or_eyre("Language file id was not a string")
					.intentional()?
			)?,
			resource_type: T::RESOURCE_TYPE,
			data: data.into()
		}
		.into(),
	])
}

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_CLNG: Analyser = Analyser {
	file_type: "clng.json",
	analyse: analyse_overwrite_language::<CascadingLanguageDependencies>
};

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_DITL: Analyser = Analyser {
	file_type: "ditl.json",
	analyse: analyse_overwrite_language::<DialogSoundTemplateList>
};

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_DLGE: Analyser = Analyser {
	file_type: "dlge.json",
	analyse: analyse_overwrite_language::<SweetDialogEvent>
};

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_LOCR: Analyser = Analyser {
	file_type: "locr.json",
	analyse: analyse_overwrite_language::<LocalizedTextResource>
};

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_RTLV: Analyser = Analyser {
	file_type: "rtlv.json",
	analyse: analyse_overwrite_language::<RuntimeLocalizedVideo>
};

const HUD_LOCALISATION_WOA: RuntimeID =
	rid!("[assembly:/localization/hitman6/conversations/ui/pro/hud.sweetmenutext].pc_localized-textlist");

const HUD_LOCALISATION_FL: RuntimeID =
	rid!("[assembly:/_knt/localization/knt/conversations/ui/ui_menutext.sweetmenutext].localized-textlist");

fn hud_localisation(game: GlacierGame) -> RuntimeID {
	match game {
		GlacierGame::FL => HUD_LOCALISATION_FL,
		_ => HUD_LOCALISATION_WOA
	}
}

#[derive(Serialize, Deserialize, Clone, Debug, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct AddLocalisation {
	#[rune(get, set)]
	pub data: Vec<(NonEmptyString, Localisation)>
}

register_operation!(AddLocalisation);

impl GraphOperation for AddLocalisation {
	fn get_required(&self, platform: VersionPlatform) -> Vec<RuntimeID> {
		vec![hud_localisation(platform.version)]
	}

	fn get_affected(&self, platform: VersionPlatform) -> Vec<RuntimeID> {
		vec![hud_localisation(platform.version)]
	}

	fn get_hash(&self) -> u64 {
		xxh3_64(
			&serde_brief::to_vec_with_config(
				self,
				serde_brief::Config {
					use_indices: true,
					..Default::default()
				}
			)
			.expect("Couldn't serialise operation")
		)
	}

	async fn evaluate(self, attribution: Attribution, state: Arc<State<impl World>>) -> Result<Vec<Mutation>> {
		patch_locr(
			&state,
			&attribution,
			hud_localisation(state.game.version),
			|languages| {
				for (key, localisation) in self.data {
					let hash = format!("{:08X}", HashKind::Line.hash_name(&key));
					let first = localisation
						.first_specified()
						.ok_or_eyre("No languages specified")
						.intentional()?;

					for lang in &state.game.languages {
						let mut value = localisation
							.languages()
							.iter()
							.find(|(_, code, _)| lang == code)
							.and_then(|(_, _, v)| v.as_ref());

						// es-MX falls back to Spanish before the first specified
						// Value will be Some(&None) for explicit first specified, so no fallback there
						if lang == "mx" {
							value = value.or(localisation.spanish.as_ref());
						}

						if let Some(lines) = languages.get_mut(lang) {
							lines.insert(
								hash.to_owned(),
								value.cloned().flatten().unwrap_or_else(|| first.to_owned()).into()
							);
						}
					}
				}
				Ok(())
			}
		)
		.await
	}
}

#[derive(Serialize, Deserialize, Clone, Debug, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct OverrideLocalisation {
	#[rune(get, set)]
	pub id: RuntimeID,

	#[rune(get, set)]
	pub data: Vec<(NonEmptyString, Localisation)>
}

register_operation!(OverrideLocalisation);

impl GraphOperation for OverrideLocalisation {
	fn get_required(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.id.to_owned()]
	}

	fn get_affected(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.id.to_owned()]
	}

	fn get_hash(&self) -> u64 {
		xxh3_64(
			&serde_brief::to_vec_with_config(
				self,
				serde_brief::Config {
					use_indices: true,
					..Default::default()
				}
			)
			.expect("Couldn't serialise operation")
		)
	}

	async fn evaluate(self, attribution: Attribution, state: Arc<State<impl World>>) -> Result<Vec<Mutation>> {
		patch_locr(&state, &attribution, self.id, |languages| {
			for (key, localisation) in self.data {
				let first = localisation
					.first_specified()
					.ok_or_eyre("No languages specified")
					.intentional()?;

				for (_, lang, value) in localisation.languages() {
					if let Some(value) = value {
						if lang == "en" {
							check_and_insert(
								&state,
								&attribution,
								languages,
								"xx".parse()?,
								&key,
								value.as_ref().unwrap_or(first)
							)?;
						}

						check_and_insert(
							&state,
							&attribution,
							languages,
							lang.parse()?,
							&key,
							value.as_ref().unwrap_or(first)
						)?;
					}
				}
			}
			Ok(())
		})
		.await
	}
}

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_LOCALISATION_PATCH: Analyser = Analyser {
	file_type: "localisation.patch.json",
	analyse: |_, _, _, _, _, file_contents| {
		let data: Value = serde_json::from_slice(&file_contents)
			.wrap_err("Localisation patch JSON was not valid JSON")
			.intentional()?;

		Ok(vec![
			OverrideLocalisation {
				id: RuntimeID::from_str(
					data.get("id")
						.ok_or_eyre("Localisation patch had no id key")
						.intentional()?
						.as_str()
						.ok_or_eyre("Localisation patch id key was not string")
						.intentional()?
				)?,
				data: serde_json::from_value::<IndexMap<NonEmptyString, Localisation>>(
					data.get("lines")
						.ok_or_eyre("Localisation patch had no lines key")
						.intentional()?
						.to_owned()
				)
				.wrap_err("Localisation patch lines were not valid")?
				.into_iter()
				.collect()
			}
			.into(),
		])
	}
};

#[derive(Serialize, Deserialize, Clone, Debug, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct WriteLocalisedLine {
	#[rune(get, set)]
	pub line: RuntimeID,

	#[rune(get, set)]
	pub loc: String
}

register_operation!(WriteLocalisedLine);

impl GraphOperation for WriteLocalisedLine {
	fn should_cache(&self) -> bool {
		false
	}

	fn get_required(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![]
	}

	fn get_affected(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.line.to_owned()]
	}

	fn get_hash(&self) -> u64 {
		xxh3_64(
			&serde_brief::to_vec_with_config(
				self,
				serde_brief::Config {
					use_indices: true,
					..Default::default()
				}
			)
			.expect("Couldn't serialise operation")
		)
	}

	async fn evaluate(self, _: Attribution, state: Arc<State<impl World>>) -> Result<Vec<Mutation>> {
		Ok(vec![Mutation::SetResourceValue {
			resource: self.line.to_owned(),
			value: ResourceState {
				metadata: ResourceMetadata {
					id: self.line,
					resource_type: resource_type!("LINE"),
					compressed: ResourceMetadata::infer_compressed(resource_type!("LINE")),
					scrambled: ResourceMetadata::infer_scrambled(resource_type!("LINE")),
					references: vec![ResourceReference {
						id: hud_localisation(state.game.version),
						flags: Default::default()
					}]
				},
				data: vec![..HashKind::Line.hash_name(&self.loc).to_le_bytes(), 0x0] // extra null byte
			}
		}])
	}
}
