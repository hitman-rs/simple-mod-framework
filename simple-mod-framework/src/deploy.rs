use std::{path::PathBuf, sync::Arc};

use color_eyre::{
	Section, SectionExt,
	eyre::{OptionExt, Result, WrapErr, eyre}
};
use delegate::delegate;
use ecow::EcoString;
use fn_wrap_err::wrap_err;
use glacier_commons::{game::GlacierGame, metadata::RuntimeID};
use glacier_formats::sdef::SoundDefinitions;
use indexmap::IndexMap;
use itertools::Itertools;
use quickentity_rs::{entity::Entity, generate_patch};
use relative_path::{RelativePath, RelativePathBuf};
use rpkg_rs::resource::{pdefs::PartitionId, resource_partition::PatchId};
use simple_mod_framework_core::{
	game::{Filesystem, GameContext, GameOutput},
	utils::ResultExt
};
use simple_mod_framework_types::{
	Config, HashMap, HashSet, Localisation, Manifest, ModID, ModOptionData, UIText, VersionPlatform
};
use tracing::instrument;
use tryvial::try_fn;

use crate::{
	analysis::{analyse, get_effective_option_values, merge_option_data},
	cache::Cache,
	diagnostics::{Diagnostic, DiagnosticKind, DiagnosticTarget},
	graph::{self, DeployGraph, GraphNode, NodeOperation, Operation},
	state::State,
	topo_sort::topological_sort,
	world::{Diagnostics, LogDiagnostics, Mods, ModsWritable, Output, Progress, World}
};

/// Sort the deploy order (stably) according to manifest directives. Returns whether the deploy order was modified.
#[try_fn]
#[instrument(skip_all)]
pub fn sort_deploy_order(config: &mut Config, world: &impl Mods, platform: VersionPlatform) -> Result<bool> {
	let mut topo_dependencies = HashMap::<ModID, HashSet<ModID>>::default();

	for mod_id in &config.deploy_order {
		let mut manifest = (*world.get_mod_manifest(mod_id)?).to_owned();

		let default_mod_options = HashMap::default();
		let selected_mod_options = config.mod_options.get(mod_id).unwrap_or(&default_mod_options);

		let enabled_mod_versions = config
			.deploy_order
			.iter()
			.map(|mod_id| Ok((mod_id.to_owned(), world.get_mod_manifest(mod_id)?.version.0.to_owned())))
			.collect::<Result<HashMap<_, _>>>()?
			.into();

		let mut mod_options = IndexMap::default();
		for option in &manifest.options {
			get_effective_option_values(
				world,
				platform,
				config,
				&enabled_mod_versions,
				selected_mod_options,
				&mut mod_options,
				option
			)?;
		}

		for option in manifest.options {
			merge_option_data(
				world,
				platform,
				config,
				&enabled_mod_versions,
				&mod_options,
				&mut manifest.data,
				option
			)?;
		}

		for deploy_after in &manifest.data.deploy_after {
			if config.deploy_order.contains(&deploy_after.id)
				&& deploy_after
					.version
					.matches(&world.get_mod_manifest(&deploy_after.id)?.version)
			{
				// This mod should deploy after the other mod, which means it "depends" on it
				topo_dependencies
					.entry(mod_id.to_owned())
					.or_default()
					.insert(deploy_after.id.to_owned());
			}
		}

		for deploy_before in &manifest.data.deploy_before {
			if config.deploy_order.contains(&deploy_before.id)
				&& deploy_before
					.version
					.matches(&world.get_mod_manifest(&deploy_before.id)?.version)
			{
				// This mod should deploy before the other mod, which means the other mod "depends" on this one
				topo_dependencies
					.entry(deploy_before.id.to_owned())
					.or_default()
					.insert(mod_id.to_owned());
			}
		}
	}

	let new = topological_sort(
		config
			.deploy_order
			.iter()
			.map(|id| {
				(
					id.to_owned(),
					topo_dependencies
						.get(id)
						.map(|x| x.to_owned())
						.unwrap_or_default()
						.into_iter()
						.collect()
				)
			})
			.collect_vec()
	)
	.wrap_err("Couldn't sort mods")
	.intentional()
	.note(
		"this happens when some mod X needs to deploy both before and after another mod Y, because of \
		 deployBefore/deployAfter manifest entries"
	)
	.suggestion("remove any recently added mods and try again")
	.with_section(|| {
		config
			.deploy_order
			.iter()
			.filter_map(|mod_id| {
				let manifest = world.get_mod_manifest(mod_id).ok()?;
				if manifest.data.deploy_before.is_empty() && manifest.data.deploy_after.is_empty() {
					None
				} else {
					Some(format!(
						"{}\n- must deploy before: {}\n- must deploy after: {}",
						manifest.id,
						manifest
							.data
							.deploy_before
							.iter()
							.map(|x| x.to_string())
							.collect_vec()
							.join(", "),
						manifest
							.data
							.deploy_after
							.iter()
							.map(|x| x.to_string())
							.collect_vec()
							.join(", ")
					))
				}
			})
			.collect_vec()
			.join("\n\n")
			.header("Manifest entries:")
	})
	.with_section(|| {
		topo_dependencies
			.iter()
			.map(|(m, deps)| {
				format!(
					"{}: must deploy after {}",
					m,
					deps.iter().map(|x| x.to_string()).collect_vec().join(", ")
				)
			})
			.collect_vec()
			.join("\n")
			.header("Final calculation:")
	})?;

	let changed = config.deploy_order != new;
	config.deploy_order = new;
	changed
}

/// Apply all possible automatic migrations to the graph and persist them (by overwriting the mod files on disk).
/// Will automatically re-analyse the graph as many times as necessary.
#[try_fn]
#[instrument(skip_all)]
#[wrap_err("Couldn't apply automatic migrations")]
pub fn migrate(
	config: &Arc<Config>,
	world: &Arc<impl Mods + ModsWritable + Diagnostics + Send + Sync + 'static>,
	game: &Arc<GameContext>,
	cache: &Cache,
	deploy_graph: &mut DeployGraph,
	enums: &mut HashMap<String, HashMap<String, i64>>,
	peacock_plugins: &mut Vec<PathBuf>,
	sdk_mods: &mut Vec<(ModID, PathBuf)>,
	restore_resources: &mut HashMap<RuntimeID, ModID>
) -> Result<()> {
	loop {
		let mut need_reanalysis = false;

		let all_relevant_resources = deploy_graph
			.nodes()
			.values()
			.flat_map(|node| node.operation.resource_deps((&**game).into()))
			.collect::<HashSet<_>>();

		for mod_id in &config.deploy_order {
			let mut manifest = (*world.get_mod_manifest(mod_id)?).to_owned();

			fn handle_uitext(data: &mut UIText) {
				if data.french() == data.first_specified() && data.first_specified_locale() != Some("fr") {
					data.set_french(Some(None));
				}

				if data.italian() == data.first_specified() && data.first_specified_locale() != Some("it") {
					data.set_italian(Some(None));
				}

				if data.german() == data.first_specified() && data.first_specified_locale() != Some("de") {
					data.set_german(Some(None));
				}

				if data.spanish() == data.first_specified() && data.first_specified_locale() != Some("es") {
					data.set_spanish(Some(None));
				}

				if data.russian() == data.first_specified() && data.first_specified_locale() != Some("ru") {
					data.set_russian(Some(None));
				}

				if data.spanish_mexico() == data.first_specified() && data.first_specified_locale() != Some("es-MX") {
					data.set_spanish_mexico(Some(None));
				}

				if data.portuguese_brazil() == data.first_specified() && data.first_specified_locale() != Some("pt-BR")
				{
					data.set_portuguese_brazil(Some(None));
				}

				if data.polish() == data.first_specified() && data.first_specified_locale() != Some("pl") {
					data.set_polish(Some(None));
				}

				if data.chinese_simplified() == data.first_specified()
					&& data.first_specified_locale() != Some("zh-Hans")
				{
					data.set_chinese_simplified(Some(None));
				}

				if data.japanese() == data.first_specified() && data.first_specified_locale() != Some("ja") {
					data.set_japanese(Some(None));
				}

				if data.chinese_traditional() == data.first_specified()
					&& data.first_specified_locale() != Some("zh-Hant")
				{
					data.set_chinese_traditional(Some(None));
				}

				if data.korean() == data.first_specified() && data.first_specified_locale() != Some("ko") {
					data.set_korean(Some(None));
				}

				if data.turkish() == data.first_specified() && data.first_specified_locale() != Some("tr") {
					data.set_turkish(Some(None));
				}
			}

			fn handle_localisation(data: &mut Localisation) {
				if data
					.french
					.as_ref()
					.is_some_and(|specified| specified.as_ref() == data.first_specified())
					&& data.first_specified_locale() != Some("fr")
				{
					data.french = Some(None);
				}

				if data
					.italian
					.as_ref()
					.is_some_and(|specified| specified.as_ref() == data.first_specified())
					&& data.first_specified_locale() != Some("it")
				{
					data.italian = Some(None);
				}

				if data
					.german
					.as_ref()
					.is_some_and(|specified| specified.as_ref() == data.first_specified())
					&& data.first_specified_locale() != Some("de")
				{
					data.german = Some(None);
				}

				if data
					.spanish
					.as_ref()
					.is_some_and(|specified| specified.as_ref() == data.first_specified())
					&& data.first_specified_locale() != Some("es")
				{
					data.spanish = Some(None);
				}

				if data
					.spanish_mexico
					.as_ref()
					.is_some_and(|specified| specified.as_ref() == data.first_specified())
					&& data.first_specified_locale() != Some("es-MX")
				{
					data.spanish_mexico = Some(None);
				}

				if data
					.portuguese_brazil
					.as_ref()
					.is_some_and(|specified| specified.as_ref() == data.first_specified())
					&& data.first_specified_locale() != Some("pt-BR")
				{
					data.portuguese_brazil = Some(None);
				}

				if data
					.turkish
					.as_ref()
					.is_some_and(|specified| specified.as_ref() == data.first_specified())
					&& data.first_specified_locale() != Some("tr")
				{
					data.turkish = Some(None);
				}

				if data
					.polish
					.as_ref()
					.is_some_and(|specified| specified.as_ref() == data.first_specified())
					&& data.first_specified_locale() != Some("pl")
				{
					data.polish = Some(None);
				}

				if data
					.russian
					.as_ref()
					.is_some_and(|specified| specified.as_ref() == data.first_specified())
					&& data.first_specified_locale() != Some("ru")
				{
					data.russian = Some(None);
				}

				if data
					.chinese_simplified
					.as_ref()
					.is_some_and(|specified| specified.as_ref() == data.first_specified())
					&& data.first_specified_locale() != Some("zh-Hans")
				{
					data.chinese_simplified = Some(None);
				}

				if data
					.chinese_traditional
					.as_ref()
					.is_some_and(|specified| specified.as_ref() == data.first_specified())
					&& data.first_specified_locale() != Some("zh-Hant")
				{
					data.chinese_traditional = Some(None);
				}

				if data
					.japanese
					.as_ref()
					.is_some_and(|specified| specified.as_ref() == data.first_specified())
					&& data.first_specified_locale() != Some("ja")
				{
					data.japanese = Some(None);
				}

				if data
					.korean
					.as_ref()
					.is_some_and(|specified| specified.as_ref() == data.first_specified())
					&& data.first_specified_locale() != Some("ko")
				{
					data.korean = Some(None);
				}
			}

			#[try_fn]
			fn handle_restore_resources(
				game: &GameContext,
				all_relevant_resources: &HashSet<RuntimeID>,
				restore_resources: &mut Vec<RuntimeID>
			) -> Result<()> {
				*restore_resources = std::mem::take(restore_resources).into_iter().unique().collect();
				restore_resources.retain(|id| game.deleted_resources.contains_key(id));

				for specified in restore_resources.clone() {
					let mut stack = vec![specified];
					while let Some(res) = stack.pop() {
						if let Some((partition, patch_id)) = game.deleted_resources.get(&res)
							&& let Some(partition) = game.get_partition(partition)
							&& let Some(res_info) = partition.packages[patch_id].resources().get(&game.to_rrid(res))
						{
							if res != specified {
								restore_resources.retain(|&x| x != res);
							}

							for (ref_id, _) in res_info.references() {
								let ref_id = RuntimeID::try_from(ref_id)?;
								if game.deleted_resources.contains_key(&ref_id)
									&& !all_relevant_resources.contains(&ref_id)
								{
									stack.push(ref_id);
								}
							}
						}
					}
				}
			}

			#[try_fn]
			fn recurse_option(
				game: &GameContext,
				all_relevant_resources: &HashSet<RuntimeID>,
				option: &mut ModOptionData
			) -> Result<()> {
				match option {
					ModOptionData::Boolean {
						name,
						description,
						conditions,
						data,
						..
					}
					| ModOptionData::Number {
						name,
						description,
						conditions,
						data,
						..
					}
					| ModOptionData::Color {
						name,
						description,
						conditions,
						data,
						..
					}
					| ModOptionData::String {
						name,
						description,
						conditions,
						data,
						..
					} => {
						handle_uitext(name);
						description.as_mut().map(handle_uitext);

						for condition in &mut conditions.required_conditions {
							handle_uitext(&mut condition.explanation);
						}

						for condition in &mut conditions.incompatible_conditions {
							handle_uitext(&mut condition.explanation);
						}

						for loc in data.localisation.values_mut() {
							handle_localisation(loc);
						}

						handle_restore_resources(game, all_relevant_resources, &mut data.restore_resources)?;
					}

					ModOptionData::Conditional { data, .. } => {
						for loc in data.localisation.values_mut() {
							handle_localisation(loc);
						}

						handle_restore_resources(game, all_relevant_resources, &mut data.restore_resources)?;
					}

					ModOptionData::Selection {
						name,
						description,
						conditions,
						data,
						options,
						..
					} => {
						handle_uitext(name);
						description.as_mut().map(handle_uitext);

						for condition in &mut conditions.required_conditions {
							handle_uitext(&mut condition.explanation);
						}

						for condition in &mut conditions.incompatible_conditions {
							handle_uitext(&mut condition.explanation);
						}

						for loc in data.localisation.values_mut() {
							handle_localisation(loc);
						}

						handle_restore_resources(game, all_relevant_resources, &mut data.restore_resources)?;

						for option in options.iter_mut() {
							handle_uitext(&mut option.name);
							option.description.as_mut().map(handle_uitext);

							for condition in &mut option.conditions.required_conditions {
								handle_uitext(&mut condition.explanation);
							}

							for condition in &mut option.conditions.incompatible_conditions {
								handle_uitext(&mut condition.explanation);
							}

							for loc in option.data.localisation.values_mut() {
								handle_localisation(loc);
							}

							handle_restore_resources(game, all_relevant_resources, &mut data.restore_resources)?;
						}
					}

					ModOptionData::OptionGroup {
						name,
						description,
						hidden_description,
						data,
						presets,
						options,
						..
					} => {
						handle_uitext(name);
						description.as_mut().map(handle_uitext);
						hidden_description.as_mut().map(handle_uitext);

						for loc in data.localisation.values_mut() {
							handle_localisation(loc);
						}

						handle_restore_resources(game, all_relevant_resources, &mut data.restore_resources)?;

						for preset in presets {
							handle_uitext(&mut preset.name);
							preset.description.as_mut().map(handle_uitext);
						}

						options
							.iter_mut()
							.try_for_each(|opt| recurse_option(game, all_relevant_resources, &mut opt.data))?;
					}
				}
			}

			handle_uitext(&mut manifest.name);
			handle_uitext(&mut manifest.description);

			for condition in &mut manifest.conditions.required_conditions {
				handle_uitext(&mut condition.explanation);
			}

			for condition in &mut manifest.conditions.incompatible_conditions {
				handle_uitext(&mut condition.explanation);
			}

			for preset in &mut manifest.presets {
				handle_uitext(&mut preset.name);
				preset.description.as_mut().map(handle_uitext);
			}

			for loc in manifest.data.localisation.values_mut() {
				handle_localisation(loc);
			}

			handle_restore_resources(game, &all_relevant_resources, &mut manifest.data.restore_resources)?;

			manifest
				.options
				.iter_mut()
				.try_for_each(|opt| recurse_option(game, &all_relevant_resources, &mut opt.data))?;

			if manifest != *world.get_mod_manifest(mod_id)? {
				world.emit_diagnostic(Diagnostic {
					kind: DiagnosticKind::ApplyingMigration {
						message: "Localisation entries not requiring translation (whose translation is the same as \
						          the original) will be set to null and unnecessary restoreResources entries will be \
						          removed."
							.into()
					},
					target: DiagnosticTarget::Mod {
						mod_id: mod_id.to_owned()
					}
				})?;

				world.write_mod_manifest(mod_id, manifest)?;

				need_reanalysis = true;
			}
		}

		for node in deploy_graph
			.nodes()
			.values()
			.filter(|node| node.attribution.script_identifier.is_none())
		{
			if let NodeOperation::Uncached(operation) = &node.operation {
				// TEMP/TBLU -> entity.patch.json
				if let Operation::OverwriteRawResource(graph::OverwriteRawResource { id, data }) = &**operation
					&& data.metadata.resource_type == "TEMP"
					&& game.vanilla_resources.contains_key(id)
				{
					macro_rules! impl_game {
						($game:ident, $factory:ident) => {{
							let factory =
								glacier_bin1::deserialize::<glacier_bin1::game::$game::$factory>(&data.data)
									.wrap_err("Couldn't convert TEMP file")
									.intentional()?;

							let file_path = &node.attribution.source;
							let metadata_path = file_path.with_extension("TEMP.metadata.json");

							let tblu_hash = data
								.metadata
								.references
								.get(usize::try_from(factory.blueprint_index_in_resource_header)?)
								.ok_or_eyre("Blueprint index invalid")
								.intentional()?
								.resource;

							if let Some(tblu_node) = deploy_graph
								.nodes()
								.values()
								.filter(|tblu_node| tblu_node.attribution.script_identifier.is_none())
								.find(|tblu_node| {
									node.attribution.mod_id == tblu_node.attribution.mod_id
										&& matches!(
											&tblu_node.operation,
											NodeOperation::Uncached(op)
												if matches!(
													&**op,
													Operation::OverwriteRawResource(graph::OverwriteRawResource { id, .. })
														if *id == tblu_hash
												)
										)
								}) {
								let tblu_path = &tblu_node.attribution.source;
								let tblu_metadata_path = tblu_path.with_extension("TBLU.metadata.json");
								if world.read_mod_file(&node.attribution.mod_id, tblu_path).is_ok()
									&& let NodeOperation::Uncached(op) = &tblu_node.operation
									&& let Operation::OverwriteRawResource(graph::OverwriteRawResource {
										data: tblu_data, ..
									}) = &**op
								{
									// Convert to patch
									world.emit_diagnostic(Diagnostic {
										kind: DiagnosticKind::ApplyingMigration {
											message: format!(
												"This mod overwrites a base game entity ({id}) with a raw resource. This \
												will be converted into a patch."
											)
										},
										target: node.attribution.to_diagnostic_target()
									})?;

									let blueprint =
										glacier_bin1::deserialize::<glacier_bin1::game::$game::STemplateEntityBlueprint>(
											&tblu_data.data
										)
										.wrap_err("Couldn't convert TBLU file")
										.intentional()?;

									let entity = Entity::from_game(
										&factory,
										&data.metadata.to_owned(),
										&blueprint,
										&tblu_data.metadata.to_owned(),
										true
									)
									.map_err(|x| eyre!("QuickEntity error: {:?}", x))?;

									let (vanilla_fac_meta, vanilla_fac_data) = game.extract(data.metadata.id)?;
									let (vanilla_blu_meta, vanilla_blu_data) = game.extract(tblu_data.metadata.id)?;

									let vanilla_fac = glacier_bin1::deserialize::<
										glacier_bin1::game::$game::$factory
									>(&vanilla_fac_data)?;

									let vanilla_blu = glacier_bin1::deserialize::<
										glacier_bin1::game::$game::STemplateEntityBlueprint
									>(&vanilla_blu_data)?;

									let vanilla_entity = Entity::from_game(
										&vanilla_fac,
										&vanilla_fac_meta,
										&vanilla_blu,
										&vanilla_blu_meta,
										true
									)
									.map_err(|x| eyre!("QuickEntity error: {:?}", x))?;

									let patch = generate_patch(&vanilla_entity, &entity)
										.map_err(|x| eyre!("QuickEntity error: {:?}", x))?;

									world.remove_mod_file(&node.attribution.mod_id, file_path)?;
									world.remove_mod_file(&node.attribution.mod_id, &metadata_path)?;
									world.remove_mod_file(&node.attribution.mod_id, tblu_path)?;
									world.remove_mod_file(&node.attribution.mod_id, &tblu_metadata_path)?;

									world.write_mod_file(
										&node.attribution.mod_id,
										&file_path.with_file_name(format!("{}.entity.patch.json", id.to_hash())),
										&serde_json::to_vec(&patch)?
									)?;

									need_reanalysis = true;
								}
							}
						}};
					}

					match game.version {
						GlacierGame::H1 => impl_game!(h1, STemplateEntity),
						GlacierGame::H2 => impl_game!(h2, STemplateEntityFactory),
						GlacierGame::H3 => impl_game!(h3, STemplateEntityFactory),
						GlacierGame::FL => impl_game!(fl, STemplateEntityFactory)
					}
				}

				// SDEF -> sounddefs.patch.json
				if let Operation::OverwriteRawResource(graph::OverwriteRawResource { id, data }) = &**operation
					&& data.metadata.resource_type == "SDEF"
					&& game.vanilla_resources.contains_key(id)
				{
					let file_path = &node.attribution.source;

					world.emit_diagnostic(Diagnostic {
						kind: DiagnosticKind::ApplyingMigration {
							message: format!(
								"This mod overwrites a base game sound definitions file ({id}) with a raw resource. \
								 This will be converted into a patch."
							)
						},
						target: node.attribution.to_diagnostic_target()
					})?;

					let mut sdef = SoundDefinitions::parse(game.version, &data.data, &data.metadata)
						.wrap_err("Couldn't parse SDEF file")?;

					let vanilla_sdef = SoundDefinitions::parse(
						game.version,
						&game.get_data(*id)?,
						&game.get_metadata(*id).ok_or_eyre("Vanilla SDEF not found")?.1
					)
					.wrap_err("Couldn't parse SDEF file")?;

					sdef.name = sdef.name.filter(|x| !vanilla_sdef.name.is_some_and(|y| *x == y));

					sdef.definitions
						.retain(|k, v| vanilla_sdef.definitions.get(k) != Some(v));

					if sdef.name.is_some() || !sdef.definitions.is_empty() {
						let new_path = file_path.with_extension("sounddefs.patch.json");
						world.write_mod_file(&node.attribution.mod_id, &new_path, &serde_json::to_vec(&sdef)?)?;
					}

					world.remove_mod_file(&node.attribution.mod_id, file_path)?;
					world.remove_mod_file(
						&node.attribution.mod_id,
						&file_path.with_extension("SDEF.metadata.json")
					)?;

					need_reanalysis = true;
				}
			}
		}

		if need_reanalysis {
			(*deploy_graph, *enums, *peacock_plugins, *sdk_mods, *restore_resources) =
				analyse(config, world, game, cache)?;
			continue;
		} else {
			break;
		}
	}
}

#[try_fn]
#[instrument(skip(cache, state, node, reverse_dependencies))]
pub async fn apply_graph_node(
	cache: Arc<Cache>,
	state: Arc<State<impl World + Mods + Progress>>,
	id: EcoString,
	node: GraphNode,
	reverse_dependencies: Vec<Vec<RuntimeID>>
) -> Result<EcoString> {
	let attribution = node.attribution.to_owned();

	let resources_to_possibly_stage = node.operation.resource_deps((&*state.game).into());

	let warn_on_identical = node.operation.warn_on_identical();

	let mutations = node.evaluate(&cache, &state, &id).await.wrap_err_with(|| {
		format!(
			"Couldn't apply graph operation {} - {}",
			attribution.mod_id, attribution.source
		)
	})?;

	for mutation in mutations {
		state.apply(&attribution, mutation, warn_on_identical).await?;
	}

	for resource in resources_to_possibly_stage {
		if !reverse_dependencies
			.iter()
			.any(|resources| resources.contains(&resource))
		{
			// This operation is last in its "chain" in the graph for this resource, so we can stage it
			state.stage(resource).await?;
		}
	}

	id
}

#[derive(Clone)]
pub struct DeployWorld {
	pub mods: Filesystem,
	pub output: GameOutput,
	pub diagnostics: LogDiagnostics,
	pub progress: Arc<dyn Progress + Send + Sync + 'static>
}

impl Mods for DeployWorld {
	delegate! {
		to self.mods {
			fn get_all_mods(&self) -> Result<Vec<ModID>>;
			fn get_mod_root(&self, id: &ModID) -> Option<PathBuf>;
			fn get_mod_manifest(&self, id: &ModID) -> Result<Arc<Manifest>>;
			fn read_mod_file(&self, id: &ModID, path: &RelativePath) -> Result<Vec<u8>>;
			fn read_mod_content_folder(
				&self,
				id: &ModID,
				content_folder: &RelativePath
			) -> Result<Vec<RelativePathBuf>>;
			fn read_mod_blob_folder(
				&self,
				id: &ModID,
				blob_folder: &RelativePath
			) -> Result<Vec<(String, RelativePathBuf)>>;
		}
	}
}

impl ModsWritable for DeployWorld {
	delegate! {
		to self.mods {
			fn write_mod_manifest(&self, id: &ModID, manifest: Manifest) -> Result<()>;
			fn write_mod_file(&self, id: &ModID, path: &RelativePath, data: &[u8]) -> Result<()>;
			fn remove_mod_file(&self, id: &ModID, path: &RelativePath) -> Result<()>;
		}
	}
}

impl Output for DeployWorld {
	delegate! {
		to self.output {
			fn emit_sdk_mod(&self, name: String, path: PathBuf) -> Result<()>;
			fn emit_package_definition(&self, package_definition: String) -> Result<()>;
			fn emit_thumbs(&self, thumbs: String) -> Result<()>;
			fn emit_rpkg(&self, package: (PartitionId, PatchId), contents: &[u8]) -> Result<()>;
		}
	}
}

impl Diagnostics for DeployWorld {
	delegate! {
		to self.diagnostics {
			fn emit_diagnostic(&self, diagnostic: Diagnostic) -> Result<()>;
		}
	}
}

impl Progress for DeployWorld {
	delegate! {
		to self.progress {
			fn start_progress(&self, name: &str, max: u64) -> Result<u64>;
			fn start_spinner(&self, prefix: &str, target: Option<&str>, name: &str) -> Result<u64>;
			fn advance_progress(&self, id: u64, amount: u64) -> Result<()>;
			fn finish_progress(&self, id: u64) -> Result<()>;
		}
	}
}
