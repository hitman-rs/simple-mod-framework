use std::sync::Arc;

use color_eyre::{
	Help, SectionExt,
	eyre::{Result, WrapErr, eyre}
};
use glacier_bin1::{deserialize, serialize};
use glacier_commons::{game::GlacierGame, metadata::RuntimeID, rid};
use itertools::Itertools;
use lazy_regex::regex_replace;
use petgraph::{
	Direction, Graph,
	algo::{is_cyclic_directed, tarjan_scc},
	graph::NodeIndex,
	visit::Dfs
};
use quickentity_rs::{
	apply_patch,
	entity::{Entity, EntityID, SubType},
	patch::Patch,
	variant::Variant
};
use serde::{Deserialize, Serialize};
use simple_mod_framework_core::{intentional_halt, utils::ResultExt};
use simple_mod_framework_types::{HashMap, VersionPlatform};
use xxhash_rust::xxh3::xxh3_64;

use crate::{
	analysis::{ANALYSERS, Analyser},
	diagnostics::{Diagnostic, DiagnosticKind},
	graph::{Attribution, GraphOperation, RUNE_OPERATIONS, RuneOperation, rune_operation},
	register_operation,
	state::{Mutation, ResourceState, State},
	utils::ResultArtifacts,
	world::{Diagnostics, World}
};

const SHARED_BLUEPRINT_ENTITIES: [RuntimeID; 3] = [
	rid!("[assembly:/templates/geometrytemplatenocoll.template?/geomentity01.entitytemplate].pc_entityblueprint"),
	rid!("[assembly:/templates/geometrytemplaterigidbody.template?/geomentity01.entitytemplate].pc_entityblueprint"),
	rid!("[assembly:/templates/geometrytemplatestaticcoll.template?/geomentity01.entitytemplate].pc_entityblueprint")
];

fn validate_entity(state: &State<impl World>, attribution: &Attribution, entity: &Entity) -> Result<()> {
	if SHARED_BLUEPRINT_ENTITIES.contains(&entity.blueprint) && entity.sub_entities.len() != 1 {
		intentional_halt!(
			attribution.source,
			if state.config.developer_mode {
				"Altering a geomentity01 shared-blueprint entity in an incompatible fashion causes game crashes \
				 immediately upon loading. Consider creating a new entity based on the shared-blueprint entity instead."
			} else {
				"Altering a geomentity01 shared-blueprint entity in an incompatible fashion causes game crashes \
				 immediately upon loading. Contact the mod author to resolve this."
			}
		);
	}

	{
		let mut graph: Graph<EntityID, _, _, _> = Graph::new();
		let mut nodes: HashMap<EntityID, NodeIndex> = HashMap::default();

		for (id, sub_entity) in &entity.sub_entities {
			let node = graph.add_node(*id);
			nodes.insert(*id, node);

			if let Some(parent) = sub_entity.parent.as_ref()
				&& let Some(parent) = parent.as_local()
			{
				let parent_node = *nodes.entry(parent).or_insert_with(|| graph.add_node(parent));
				graph.add_edge(parent_node, node, ());
			}
		}

		if is_cyclic_directed(&graph) {
			let cycle = tarjan_scc(&graph)
				.into_iter()
				.find(|scc| scc.len() > 1 || graph.neighbors(scc[0]).contains(&scc[0]))
				.unwrap();

			// Sort the cycle
			let mut dfs = Dfs::empty(&graph);
			let mut order = vec![];
			dfs.move_to(nodes[&entity.root_entity]);
			while let Some(node) = dfs.next(&graph) {
				if cycle.contains(&node) {
					order.push(node);
					if order.len() == cycle.len() {
						break;
					}
				}
			}
			if order.is_empty() {
				order = cycle.to_owned();
			}

			let incoming = graph
				.neighbors_directed(order[0], Direction::Incoming)
				.find(|n| !cycle.contains(n));

			return Err(eyre!(
				"A cycle in entity parents was detected; this would cause infinite loading screens if allowed"
			))
			.intentional()
			.note(
				"this occurs when a entity is the parent of another entity which is eventually the first entity's \
				 parent, making it the child of itself"
			)
			.section({
				let incoming = graph.node_weight(incoming.unwrap_or_else(|| order.remove(0))).unwrap();

				let mut s = format!("{} ({})", incoming, entity.sub_entities[incoming].name);

				for (depth, &node) in order.iter().enumerate() {
					if depth == 0 {
						s.push_str(&format!(
							"\n    ├🠚 {} ({})",
							entity.sub_entities[graph.node_weight(node).unwrap()].name,
							graph.node_weight(node).unwrap()
						));
					} else {
						s.push_str(&format!(
							"\n    │   {}⤷ {}{}",
							"    ".repeat(depth - 1),
							entity.sub_entities[graph.node_weight(node).unwrap()].name,
							graph.node_weight(node).unwrap()
						));
					}
				}

				let closing_dashes = if order.len() == 1 { 2 } else { 4 * order.len() - 3 };
				s.push_str(&format!("\n    ╰{}↵", "─".repeat(closing_dashes)));

				s.header("Detected cycle:")
			});
		}
	}

	Ok(())
}

#[derive(Serialize, Deserialize, Clone, Debug, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct ApplyQuickEntityPatch {
	#[rune(get, set)]
	pub data: Patch
}

register_operation!(ApplyQuickEntityPatch);

impl GraphOperation for ApplyQuickEntityPatch {
	fn warn_on_identical(&self) -> bool {
		false
	}

	fn get_required(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.data.factory, self.data.blueprint]
	}

	fn get_affected(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.data.factory, self.data.blueprint]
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
		log::trace!(target: attribution.source.as_str(), "Acquiring resources");

		let fac_states = state.get_resource_states(self.data.factory).await?;
		let (fac_attr, fac_res) = fac_states.back().unwrap();
		let blu_states = state.get_resource_states(self.data.blueprint).await?;
		let (blu_attr, blu_res) = blu_states.back().unwrap();

		let prev_states_artifacts = || {
			if fac_states.len() != blu_states.len() || fac_states.iter().zip(blu_states.iter()).any(|(a, b)| a.0 != b.0)
			{
				vec![("Patch being applied".into(), serde_json::to_vec(&self.data).unwrap())]
			} else {
				std::iter::once(("Patch being applied".into(), serde_json::to_vec(&self.data).unwrap()))
					.chain(
						fac_states
							.iter()
							.rev()
							.skip(1)
							.rev()
							.zip(blu_states.iter().rev().skip(1).rev())
							.map(|(fac, blu)| {
								(
									if let Some(attr) = fac.0.as_ref() {
										format!("Entity after {} - {}", attr.mod_id, attr.source)
									} else {
										"Vanilla entity".into()
									},
									serde_json::to_vec(&match state.game.version {
										GlacierGame::H1 => Entity::from_game(
											&deserialize::<glacier_bin1::game::h1::STemplateEntity>(&fac.1.data)
												.unwrap(),
											&fac.1.metadata,
											&deserialize::<glacier_bin1::game::h1::STemplateEntityBlueprint>(
												&blu.1.data
											)
											.unwrap(),
											&blu.1.metadata,
											true
										)
										.map_err(|x| eyre!("QuickEntity error: {:?}", x))
										.unwrap(),

										GlacierGame::H2 => Entity::from_game(
											&deserialize::<glacier_bin1::game::h2::STemplateEntityFactory>(&fac.1.data)
												.unwrap(),
											&fac.1.metadata,
											&deserialize::<glacier_bin1::game::h2::STemplateEntityBlueprint>(
												&blu.1.data
											)
											.unwrap(),
											&blu.1.metadata,
											true
										)
										.map_err(|x| eyre!("QuickEntity error: {:?}", x))
										.unwrap(),

										GlacierGame::H3 => Entity::from_game(
											&deserialize::<glacier_bin1::game::h3::STemplateEntityFactory>(&fac.1.data)
												.unwrap(),
											&fac.1.metadata,
											&deserialize::<glacier_bin1::game::h3::STemplateEntityBlueprint>(
												&blu.1.data
											)
											.unwrap(),
											&blu.1.metadata,
											true
										)
										.map_err(|x| eyre!("QuickEntity error: {:?}", x))
										.unwrap(),

										GlacierGame::FL => Entity::from_game(
											&deserialize::<glacier_bin1::game::fl::STemplateEntityFactory>(&fac.1.data)
												.unwrap(),
											&fac.1.metadata,
											&deserialize::<glacier_bin1::game::fl::STemplateEntityBlueprint>(
												&blu.1.data
											)
											.unwrap(),
											&blu.1.metadata,
											true
										)
										.map_err(|x| eyre!("QuickEntity error: {:?}", x))
										.unwrap()
									})
									.unwrap()
								)
							})
					)
					.collect()
			}
		};

		let last_state_binary_artifact = || {
			[
				(
					if let Some(fac_attr) = fac_attr {
						format!("Factory after {} - {}", fac_attr.mod_id, fac_attr.source)
					} else {
						"Vanilla factory".into()
					},
					fac_res.data.to_owned()
				),
				(
					if let Some(blu_attr) = blu_attr {
						format!("Blueprint after {} - {}", blu_attr.mod_id, blu_attr.source)
					} else {
						"Vanilla blueprint".into()
					},
					blu_res.data.to_owned()
				)
			]
		};

		let last_state_artifact = || {
			[(
				match (fac_attr.as_ref(), blu_attr.as_ref()) {
					(None, None) => "Vanilla entity".into(),
					(Some(fac_attr), Some(blu_attr)) if fac_attr == blu_attr => {
						format!("Entity after {} - {}", fac_attr.mod_id, fac_attr.source)
					}
					(Some(fac_attr), None) => format!(
						"Entity after factory modified by {} - {}, vanilla TBLU",
						fac_attr.mod_id, fac_attr.source
					),
					(None, Some(blu_attr)) => format!(
						"Entity after blueprint modified by {} - {}, vanilla TEMP",
						blu_attr.mod_id, blu_attr.source
					),
					(Some(fac_attr), Some(blu_attr)) => format!(
						"Entity after factory modified by {} - {}, blueprint modified by {} - {}",
						fac_attr.mod_id, fac_attr.source, blu_attr.mod_id, blu_attr.source
					)
				},
				serde_json::to_vec(&match state.game.version {
					GlacierGame::H1 => Entity::from_game(
						&deserialize::<glacier_bin1::game::h1::STemplateEntity>(&fac_res.data).unwrap(),
						&fac_res.metadata,
						&deserialize::<glacier_bin1::game::h1::STemplateEntityBlueprint>(&blu_res.data).unwrap(),
						&blu_res.metadata,
						true
					)
					.map_err(|x| eyre!("QuickEntity error: {:?}", x))
					.unwrap(),

					GlacierGame::H2 => Entity::from_game(
						&deserialize::<glacier_bin1::game::h2::STemplateEntityFactory>(&fac_res.data).unwrap(),
						&fac_res.metadata,
						&deserialize::<glacier_bin1::game::h2::STemplateEntityBlueprint>(&blu_res.data).unwrap(),
						&blu_res.metadata,
						true
					)
					.map_err(|x| eyre!("QuickEntity error: {:?}", x))
					.unwrap(),

					GlacierGame::H3 => Entity::from_game(
						&deserialize::<glacier_bin1::game::h3::STemplateEntityFactory>(&fac_res.data).unwrap(),
						&fac_res.metadata,
						&deserialize::<glacier_bin1::game::h3::STemplateEntityBlueprint>(&blu_res.data).unwrap(),
						&blu_res.metadata,
						true
					)
					.map_err(|x| eyre!("QuickEntity error: {:?}", x))
					.unwrap(),

					GlacierGame::FL => Entity::from_game(
						&deserialize::<glacier_bin1::game::fl::STemplateEntityFactory>(&fac_res.data).unwrap(),
						&fac_res.metadata,
						&deserialize::<glacier_bin1::game::fl::STemplateEntityBlueprint>(&blu_res.data).unwrap(),
						&blu_res.metadata,
						true
					)
					.map_err(|x| eyre!("QuickEntity error: {:?}", x))
					.unwrap()
				})
				.unwrap()
			)]
		};

		log::trace!(target: attribution.source.as_str(), "Converting factory/blueprint");

		let mut mutations = Vec::with_capacity(2);

		macro_rules! impl_game {
			($game:ident, $factory:ident) => {{
				let (fac, blu) = rayon::join(
					|| {
						deserialize::<glacier_bin1::game::$game::$factory>(&fac_res.data)
							.wrap_err("Couldn't deserialise factory")
					},
					|| {
						deserialize::<glacier_bin1::game::$game::STemplateEntityBlueprint>(&blu_res.data)
							.wrap_err("Couldn't deserialise blueprint")
					}
				);

				let (fac, blu) = (
					fac.with_artifacts(|| {
						prev_states_artifacts()
							.into_iter()
							.chain(last_state_binary_artifact())
							.collect()
					})?,
					blu.with_artifacts(|| {
						prev_states_artifacts()
							.into_iter()
							.chain(last_state_binary_artifact())
							.collect()
					})?
				);

				log::trace!(target: attribution.source.as_str(), "Converting entity");

				let mut entity = Entity::from_game(&fac, &fac_res.metadata, &blu, &blu_res.metadata, true)
					.map_err(|x| eyre!("QuickEntity error: {:?}", x))
					.intentional()
					.with_artifacts(|| {
						prev_states_artifacts()
							.into_iter()
							.chain(last_state_binary_artifact())
							.collect()
					})?;

				drop(fac);
				drop(blu);

				log::trace!(target: attribution.source.as_str(), "Applying patch");

				let modified = apply_patch(&mut entity, self.data.to_owned(), |diagnostic| {
					let _ = state.world.emit_diagnostic(Diagnostic {
						kind: DiagnosticKind::QuickEntityPatchDiagnostic {
							diagnostic: diagnostic.to_string()
						},
						target: attribution.to_diagnostic_target()
					});
				})
				.map_err(|x| eyre!("QuickEntity error: {:?}", x))
				.intentional()
				.with_artifacts(|| {
					prev_states_artifacts()
						.into_iter()
						.chain(last_state_artifact())
						.chain([(
							"Working copy of entity (some patches may have already been applied!)".into(),
							serde_json::to_vec(&entity).unwrap()
						)])
						.collect()
				})?;

				if !modified {
					state.world.emit_diagnostic(Diagnostic {
						kind: DiagnosticKind::QuickEntityPatchNoEffect,
						target: attribution.to_diagnostic_target()
					})?;
				}

				validate_entity(&state, &attribution, &entity)?;

				for sub_entity in entity.sub_entities.values() {
					if sub_entity.factory.id
						== rid!("[assembly:/templates/ui/mapexportentities.template?/menumap.entitytemplate].pc_entitytype")
						&& let Some(res) = sub_entity.properties.get("m_pMetaDataResource")
						&& let Variant::Resource(_, Some(res)) = &res.value
					{
						mutations.push(Mutation::RegisterWorldMapMetadata { id: res.id });
					}
				}

				log::trace!(target: attribution.source.as_str(), "Converting back to BIN1");

				let (fac, fac_meta, blu, blu_meta): (glacier_bin1::game::$game::$factory, _, _, _) = entity
					.to_game()
					.map_err(|x| eyre!("QuickEntity error: {:?}", x))
					.intentional()
					.with_artifacts(|| {
						prev_states_artifacts()
							.into_iter()
							.chain(last_state_artifact())
							.chain(std::iter::once((
								"Entity after patch".into(),
								serde_json::to_vec(&entity).unwrap()
							)))
							.collect()
					})?;

				log::trace!(target: attribution.source.as_str(), "Serialising");

				let (fac_data, blu_data) = rayon::join(
					|| {
						let after_patch_artifacts = || {
							prev_states_artifacts()
								.into_iter()
								.chain(last_state_artifact())
								.chain([
									("Entity after patch".into(), serde_json::to_vec(&entity).unwrap()),
									("Factory after patch".into(), serde_json::to_vec(&fac).unwrap())
								])
								.collect()
						};

						serialize(&fac)
							.intentional()
							.with_artifacts(after_patch_artifacts)
					},
					|| {
						let after_patch_artifacts = || {
							prev_states_artifacts()
								.into_iter()
								.chain(last_state_artifact())
								.chain([
									("Entity after patch".into(), serde_json::to_vec(&entity).unwrap()),
									("Blueprint after patch".into(), serde_json::to_vec(&blu).unwrap())
								])
								.collect()
						};

						serialize(&blu)
							.intentional()
							.with_artifacts(after_patch_artifacts)
					}
				);

				log::trace!(target: attribution.source.as_str(), "Finalising");

				mutations.push(Mutation::SetResourceValue {
					resource: self.data.factory,
					value: ResourceState {
						metadata: fac_meta,
						data: fac_data?
					}
				});

				mutations.push(Mutation::SetResourceValue {
					resource: self.data.blueprint,
					value: ResourceState {
						metadata: blu_meta,
						data: blu_data?
					}
				});

				if (entity.sub_type == SubType::Scene || entity.sub_type == SubType::Brick)
					&& let Some(path) = entity.factory.get_path()
				{
					mutations.push(Mutation::AddPackageDefinitionRoots {
						roots: vec![regex_replace!(r"\.pc_([a-z_]+)$", &path, ".$1").into()]
					});
				}
			}}
		}

		match state.game.version {
			GlacierGame::H1 => impl_game!(h1, STemplateEntity),
			GlacierGame::H2 => impl_game!(h2, STemplateEntityFactory),
			GlacierGame::H3 => impl_game!(h3, STemplateEntityFactory),
			GlacierGame::FL => impl_game!(fl, STemplateEntityFactory)
		}

		Ok(mutations)
	}
}

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_PATCH: Analyser = Analyser {
	file_type: "entity.patch.json",
	analyse: |_, _, _, attribution, _, file_contents| match serde_json::from_slice(&file_contents)
		.wrap_err("Patch JSON was not valid QN patch")
		.intentional()
	{
		Ok(data) => Ok(vec![ApplyQuickEntityPatch { data }.into()]),
		Err(e) => {
			if [
				"variant `SubEntityOperation`",
				"integer `6`, expected version 7",
				"variant `RemoveEntityByID`"
			]
			.iter()
			.any(|x| format!("{e:?}").contains(x))
			{
				intentional_halt!(attribution, "This file appears to be a QuickEntity 3.1 file from SMFv2, which is not compatible with SMFv3. You cannot use old tools or old mods directly with SMFv3. If you are trying to upgrade a mod from SMFv2, use the Add a Mod button instead of attempting it manually. Consult the documentation at https://simple-mod-framework.gitbook.io for further information.");
			} else {
				Err(e)
			}
		}
	}
};

#[derive(Serialize, Deserialize, Clone, Debug, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct OverwriteEntity {
	#[rune(get, set)]
	pub data: Entity
}

register_operation!(OverwriteEntity);

impl GraphOperation for OverwriteEntity {
	fn warn_on_identical(&self) -> bool {
		false
	}

	fn get_required(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![]
	}

	fn get_affected(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.data.factory, self.data.blueprint]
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
		validate_entity(&state, &attribution, &self.data)?;

		let mut mutations = Vec::with_capacity(2);

		macro_rules! impl_game {
			($game:ident, $factory:ident) => {{
				let (fac, fac_meta, blu, blu_meta): (glacier_bin1::game::$game::$factory, _, _, _) = self
					.data
					.to_game()
					.map_err(|x| eyre!("QuickEntity error: {:?}", x))
					.intentional()
					.with_artifacts(|| vec![("Entity being converted".into(), serde_json::to_vec(&self.data).unwrap())])?;

				if (self.data.sub_type == SubType::Scene || self.data.sub_type == SubType::Brick)
					&& let Some(path) = self.data.factory.get_path()
				{
					mutations.push(Mutation::AddPackageDefinitionRoots {
						roots: vec![regex_replace!(r"\.pc_([a-z_]+)$", &path, ".$1").into()]
					});
				}

				for sub_entity in self.data.sub_entities.values() {
					if sub_entity.factory.id
						== rid!("[assembly:/templates/ui/mapexportentities.template?/menumap.entitytemplate].pc_entitytype")
						&& let Some(res) = sub_entity.properties.get("m_pMetaDataResource")
						&& let Variant::Resource(_, Some(res)) = &res.value
					{
						mutations.push(Mutation::RegisterWorldMapMetadata { id: res.id });
					}
				}

				let (factory, blueprint) = (self.data.factory, self.data.blueprint);
				drop(self.data);

				log::trace!(target: attribution.source.as_str(), "Serialising");

				let (fac_data, blu_data) = rayon::join(
					|| {
						let artifacts = || vec![("Converted factory".into(), serde_json::to_vec(&fac).unwrap())];

						serialize(&fac)
							.wrap_err("Couldn't serialise factory")
							.intentional()
							.with_artifacts(artifacts)
					},
					|| {
						let artifacts = || vec![("Converted blueprint".into(), serde_json::to_vec(&blu).unwrap())];

						serialize(&blu)
							.wrap_err("Couldn't serialise blueprint")
							.intentional()
							.with_artifacts(artifacts)
					}
				);

				log::trace!(target: attribution.source.as_str(), "Finalising");

				mutations.extend([
					Mutation::SetResourceValue {
						resource: factory,
						value: ResourceState {
							metadata: fac_meta,
							data: fac_data?
						}
					},
					Mutation::SetResourceValue {
						resource: blueprint,
						value: ResourceState {
							metadata: blu_meta,
							data: blu_data?
						}
					}
				]);
			}}
		}

		match state.game.version {
			GlacierGame::H1 => impl_game!(h1, STemplateEntity),
			GlacierGame::H2 => impl_game!(h2, STemplateEntityFactory),
			GlacierGame::H3 => impl_game!(h3, STemplateEntityFactory),
			GlacierGame::FL => impl_game!(fl, STemplateEntityFactory)
		}

		Ok(mutations)
	}
}

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_ENTITY: Analyser = Analyser {
	file_type: "entity.json",
	analyse: |_, _, _, attribution, _, file_contents| match serde_json::from_slice(&file_contents)
		.wrap_err("Entity JSON was not valid entity")
		.intentional()
	{
		Ok(data) => Ok(vec![OverwriteEntity { data }.into()]),
		Err(e) => {
			if [
				"missing field `factory`",
				"missing field `blueprint`",
				"missing field `subEntities`",
				"missing field `extraFactoryReferences`",
				"version `3.1`"
			]
			.iter()
			.any(|x| format!("{e:?}").contains(x))
			{
				intentional_halt!(attribution, "This file appears to be a QuickEntity 3.1 file from SMFv2, which is not compatible with SMFv3. You cannot use old tools or old mods directly with SMFv3. If you are trying to upgrade a mod from SMFv2, use the Add a Mod button instead of attempting it manually. Consult the documentation at https://simple-mod-framework.gitbook.io for further information.");
			} else {
				Err(e)
			}
		}
	}
};
