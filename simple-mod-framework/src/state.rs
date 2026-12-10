use std::{collections::VecDeque, fmt::Debug, fs, hash::Hash, path::PathBuf, sync::Arc};

use color_eyre::{
	Section,
	eyre::{OptionExt, Result, WrapErr, eyre}
};
use ecow::EcoString;
use fn_wrap_err::wrap_err;
use glacier_base::encryption::xtea::{Xtea, XteaConfig};
use glacier_commons::{
	game::GlacierGame,
	metadata::{ResourceMetadata, RuntimeID},
	rid
};
use identity_hash::BuildIdentityHasher;
use itertools::Itertools;
use lazy_regex::regex_replace_all;
use parking_lot::Mutex;
use rayon::iter::{IntoParallelIterator, IntoParallelRefIterator, ParallelIterator};
use regex::Regex;
use rpkg_rs::{
	misc::resource_id::ResourceID,
	resource::{
		package_builder::PackageResourceBuilder,
		pdefs::{
			PackageDefinitionParser, bond_parser::BondParser, h2016_parser::H2016Parser, hm2_parser::HM2Parser,
			hm3_parser::HM3Parser
		},
		resource_package::{ResourceReferenceFlags, ResourceReferenceFlagsStandard},
		runtime_resource_id::PlatformTag
	}
};
use serde::{Deserialize, Serialize};
use simple_mod_framework_core::{
	diagnostics::{Diagnostic, DiagnosticKind, DiagnosticTarget},
	game::{GameContext, REPO_ID, UNLOCKABLES_ID_FL, UNLOCKABLES_ID_WOA},
	intentional_halt,
	rkyv_helpers::AsSerde,
	utils::ResultExt
};
use simple_mod_framework_types::{Config, HashMap, HashSet, ModID, ServerSideData};
use tracing::instrument;
use tryvial::try_fn;
use uuid::Uuid;

use crate::{
	cache::Cache,
	graph::{Attribution, DeployGraph},
	scripts::JsonValue,
	world::{Mods, Output, Progress, World}
};

/// The state of a resource. Contains the metadata and the content of the resource.
#[derive(
	Hash,
	PartialEq,
	Eq,
	Serialize,
	Deserialize,
	Clone,
	better_rune_derive::Any,
	rkyv::Archive,
	rkyv::Serialize,
	rkyv::Deserialize,
)]
#[rune(item = ::simple_mod_framework)]
#[rune_derive(DEBUG_FMT, CLONE, PARTIAL_EQ, EQ)]
#[rune(constructor)]
pub struct ResourceState {
	#[rune(get, set)]
	pub metadata: ResourceMetadata,

	#[serde(with = "serde_bytes")]
	#[rune(get, set)]
	pub data: Vec<u8>
}

impl ResourceState {
	#[try_fn]
	pub fn into_builder(self, game: &GameContext) -> Result<PackageResourceBuilder> {
		let should_compress = self.metadata.compressed && self.data.len() > 1024;

		let system_memory_requirement =
			ResourceMetadata::calculate_system_memory_requirement(self.metadata.resource_type, &self.data)
				.unwrap_or(u32::MAX);

		let video_memory_requirement =
			ResourceMetadata::calculate_video_memory_requirement(self.metadata.resource_type, &self.data, game.version)
				.unwrap_or(u32::MAX);

		let mut resource = PackageResourceBuilder::from_memory(
			game.to_rrid(self.metadata.id),
			self.metadata.resource_type.as_ref(),
			self.data,
			should_compress.then_some(1),
			self.metadata.scrambled
		)
		.wrap_err("Couldn't construct resource builder")?;

		resource.with_memory_requirements(system_memory_requirement, video_memory_requirement);

		// TODO: Use legacy flags on legacy H1
		resource.with_references(
			self.metadata
				.references
				.into_iter()
				.map(|reference| {
					Ok((
						game.to_rrid(reference.resource),
						ResourceReferenceFlags::Standard(ResourceReferenceFlagsStandard::from_bits(
							reference.flags.as_modern(&game.languages).ok_or_else(|| {
								eyre!("Unknown language {} for reference", reference.flags.language.unwrap())
							})?
						))
					))
				})
				.collect::<Result<Vec<_>>>()?
		);

		resource
	}
}

impl Debug for ResourceState {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(formatter, "resource {} ({} bytes)", self.metadata.id, self.data.len())
	}
}

pub type ResourceStates = VecDeque<(Option<Attribution>, ResourceState)>;

/// The state of a specific deployment, including the working values of all resources being modified by the deployment.
pub struct DeployContext {
	pub enums: HashMap<String, HashMap<String, i64>>,

	/// The working values of all resources.
	pub resource_states: HashMap<RuntimeID, Arc<tokio::sync::Mutex<ResourceStates>>, BuildIdentityHasher<u64>>,

	/// The current state of the packagedefinition.txt file.
	pub package_definition: Mutex<String>,

	/// The current state of the thumbs.dat file.
	pub thumbs: Mutex<String>,

	/// New roots that need to be added to packagedefinition.
	pub new_roots: Mutex<HashMap<ModID, Vec<String>>>,

	pub restore_resources: HashMap<RuntimeID, Option<ModID>, BuildIdentityHasher<u64>>,

	pub server_side_data: Mutex<ServerSideData>,
	pub server_side_assets: Mutex<HashMap<Uuid, Vec<u8>>>,
	pub world_map_metadata: Mutex<HashSet<RuntimeID, BuildIdentityHasher<u64>>>
}

impl DeployContext {
	#[try_fn]
	pub fn new(config: &Config, game: &GameContext) -> Result<Self> {
		Self {
			enums: HashMap::default(),
			resource_states: HashMap::default(),
			package_definition: game.clean_package_definition.to_owned().into(),
			thumbs: {
				let data = fs::read(game.retail_path.join("thumbs.dat")).wrap_err("Couldn't read thumbs.dat")?;

				let xtea = Xtea::new(if game.version == GlacierGame::FL {
					XteaConfig::KNT
				} else {
					XteaConfig::Woa
				});

				let data = if xtea.is_encrypted_text_file(&data) {
					xtea.decrypt_text_file(&data)
						.map_err(|x| eyre!("XTEA decryption error for thumbs: {:?}", x))?
				} else {
					String::from_utf8(data)?
				};

				if let Some(boot_scene) = &config.boot_scene {
					regex_replace_all!("SCENE_FILE=.*?\r?\n", &data, &format!("SCENE_FILE={boot_scene}\n"))
						.into_owned()
						.into()
				} else if config.skip_intro && game.version != GlacierGame::FL {
					regex_replace_all!(
						"SCENE_FILE=.*?\r?\n",
						&data,
						"SCENE_FILE=assembly:/_PRO/Scenes/Frontend/MainMenu.entity\n"
					)
					.into_owned()
					.into()
				} else {
					regex_replace_all!(
						"SCENE_FILE=.*?\r?\n",
						&data,
						if game.version == GlacierGame::FL {
							"SCENE_FILE=assembly:/_knt/scenes/game.entity\n"
						} else {
							"SCENE_FILE=assembly:/_PRO/Scenes/Frontend/Boot.entity\n"
						}
					)
					.into_owned()
					.into()
				}
			},
			new_roots: Default::default(),
			restore_resources: Default::default(),
			server_side_data: Default::default(),
			server_side_assets: Default::default(),
			world_map_metadata: Default::default()
		}
	}
}

impl Clone for DeployContext {
	fn clone(&self) -> Self {
		Self {
			enums: self.enums.clone(),
			resource_states: self.resource_states.clone(),
			package_definition: self.package_definition.lock().clone().into(),
			thumbs: self.thumbs.lock().clone().into(),
			new_roots: self.new_roots.lock().clone().into(),
			restore_resources: self.restore_resources.clone(),
			server_side_data: self.server_side_data.lock().clone().into(),
			server_side_assets: self.server_side_assets.lock().clone().into(),
			world_map_metadata: self.world_map_metadata.lock().clone().into()
		}
	}
}

/// The global state of the current deployment.
pub struct State<W: World + ?Sized> {
	pub config: Arc<Config>,

	/// The TonyTools hash list.
	pub localisation_hash_list: Arc<tonytools::hashlist::HashList>,

	/// The game currently being deployed to.
	pub game: Arc<GameContext>,

	pub world: Arc<W>,

	pub deployment: DeployContext
}

impl<W: World + Mods + Output + Progress> State<W> {
	#[try_fn]
	#[instrument(skip_all)]
	#[wrap_err("Couldn't prepare state")]
	pub async fn prepare(
		&mut self,
		graph: &DeployGraph,
		enums: HashMap<String, HashMap<String, i64>>,
		peacock_plugins: Vec<PathBuf>,
		sdk_mods: Vec<(ModID, PathBuf)>,
		restore_resources: HashMap<RuntimeID, ModID>,
		cache: &Cache
	) -> Result<()> {
		self.deployment.enums = enums;

		self.deployment
			.server_side_data
			.lock()
			.peacock_plugins
			.extend(peacock_plugins);

		for (id, dll) in sdk_mods {
			self.world.emit_sdk_mod(
				format!(
					"{} - {}.dll",
					regex_replace_all!(
						"[^a-zA-Z0-9 ]",
						self.world
							.get_mod_manifest(&id)?
							.name
							.first_specified()
							.expect("No localisation specified"),
						""
					),
					dll.file_stem()
						.ok_or_eyre("Couldn't get SDK mod filename")?
						.to_string_lossy()
				),
				dll
			)?;
		}

		log::info!("Preloading resources");
		{
			let _span = tracing::info_span!("Preloading resources").entered();

			for resource in graph
				.nodes()
				.values()
				.flat_map(|node| node.operation.resource_deps((&*self.game).into()))
			{
				self.deployment
					.resource_states
					.insert(resource, tokio::sync::Mutex::new(Default::default()).into());
			}

			let preloads = graph
				.nodes()
				.iter()
				.flat_map(|(id, node)| {
					if !node.operation.should_cache() || !cache.is_node_cached(id) {
						node.operation
							.required((&*self.game).into())
							.into_iter()
							.map(|x| (node.attribution.source.as_str(), x))
							.collect()
					} else {
						vec![]
					}
				})
				.collect_vec();

			if !preloads.is_empty() {
				let progress = self
					.world
					.start_progress("Preloading resources", preloads.len() as u64)?;

				preloads.into_par_iter().try_for_each(|(attribution, spec)| {
					self.preload(attribution, spec)?;
					self.world.advance_progress(progress, 1)?;
					color_eyre::eyre::Ok(())
				})?;

				self.world.finish_progress(progress)?;
			}

			let mut restore_stack = Vec::with_capacity(restore_resources.len());
			for (id, mod_id) in restore_resources {
				if !self.game.deleted_resources.contains_key(&id) {
					self.world.emit_diagnostic(Diagnostic {
						kind: DiagnosticKind::InvalidRestoreResource { resource: id },
						target: DiagnosticTarget::Operation {
							mod_id: mod_id.to_owned(),
							source: "manifest.json".into(),
							script_identifier: None
						}
					})?;
				} else if self.deployment.resource_states.contains_key(&id) {
					// Warn if it's been manually restored by the same mod
					if graph.nodes().values().any(|node| {
						node.attribution.mod_id == mod_id && node.operation.affected((&*self.game).into()).contains(&id)
					}) {
						self.world.emit_diagnostic(Diagnostic {
							kind: DiagnosticKind::InvalidRestoreResource { resource: id },
							target: DiagnosticTarget::Operation {
								mod_id: mod_id.to_owned(),
								source: "manifest.json".into(),
								script_identifier: None
							}
						})?;
					}
				} else {
					self.deployment.restore_resources.insert(id, Some(mod_id));
					restore_stack.push(id);
				}
			}

			while let Some(res) = restore_stack.pop() {
				if let Some((partition, patch_id)) = self.game.deleted_resources.get(&res)
					&& let Some(partition) = self.game.get_partition(partition)
					&& let Some(res_info) = partition.packages[patch_id].resources().get(&self.game.to_rrid(res))
				{
					self.deployment.restore_resources.entry(res).or_insert(None);
					for (ref_id, _) in res_info.references() {
						let ref_id = RuntimeID::try_from(ref_id)?;
						if self.game.deleted_resources.contains_key(&ref_id)
							&& !self.deployment.resource_states.contains_key(&ref_id)
						{
							restore_stack.push(ref_id);
						}
					}
				}
			}
		}
	}
}

impl<W: World> State<W> {
	/// Stage a resource. This will remove all older copies of the resource from the global state. Only to be used at an end node in the graph.
	#[try_fn]
	#[wrap_err("Couldn't stage resource {id}")]
	#[instrument(skip(self))]
	pub async fn stage(&self, id: RuntimeID) -> Result<()> {
		let mut states = self
			.deployment
			.resource_states
			.get(&id)
			.ok_or_else(|| eyre!("No such resource: {id}"))?
			.lock()
			.await;

		let mut res = states.pop_back().unwrap();
		res.1.metadata.id = id;
		*states = [res].into_iter().collect();
	}

	/// Ready a resource for use by extracting it and inserting it into resource_states.
	#[try_fn]
	#[wrap_err("Couldn't preload resource {id}")]
	#[instrument(skip(self))]
	pub fn preload(&self, attribution: &str, id: RuntimeID) -> Result<()> {
		// This mutex shouldn't be contended so easier to do this in Rayon than Tokio
		let mut states = futures::executor::block_on(
			self.deployment
				.resource_states
				.get(&id)
				.ok_or_eyre("No such known resource")?
				.lock()
		);

		if !states.is_empty() {
			return Ok(());
		}

		let Some((_, metadata)) = self.game.get_metadata(id) else {
			log::debug!(target: attribution, "Resource {id} unavailable, skipping");
			return Ok(());
		};

		let data = self.game.get_data(id)?;

		states.push_back((None, ResourceState { metadata, data }));
	}

	#[try_fn]
	pub async fn get_resource(&self, required: RuntimeID) -> Result<tokio::sync::MappedMutexGuard<'_, ResourceState>> {
		tokio::sync::MutexGuard::map(
			self.get_resource_states(required).await?,
			|states: &mut ResourceStates| &mut states.back_mut().unwrap().1
		)
	}

	pub async fn get_resource_states(
		&self,
		required: RuntimeID
	) -> Result<tokio::sync::MutexGuard<'_, ResourceStates>> {
		let states = self.deployment.resource_states.get(&required).unwrap().lock().await;

		(!states.is_empty())
			.then_some(states)
			.ok_or_else(|| eyre!("Unknown resource {required}"))
			.intentional()
			.suggestion("is a resource being patched that has not yet been deployed?")
			.suggestion("is the game DLC for this location installed?")
	}

	/// Apply a mutation to the state.
	#[try_fn]
	#[wrap_err("Couldn't apply mutation to state")]
	#[instrument(skip(self))]
	pub async fn apply(&self, attribution: &Attribution, mutation: Mutation, warn_on_identical: bool) -> Result<()> {
		match mutation {
			Mutation::SetResourceValue { resource, value } => {
				let prev_refs = if let Some(states) = self.deployment.resource_states.get(&resource)
					&& let mut states = states.lock().await
					&& let Some((last_attr, last_state)) = states.back()
				{
					if *last_state == value {
						// No actual mutation to apply
						if warn_on_identical {
							self.world.emit_diagnostic(Diagnostic {
								kind: if last_attr.is_none() {
									DiagnosticKind::VanillaResourceAlreadyIdentical { resource }
								} else {
									DiagnosticKind::ModdedResourceAlreadyIdentical { resource }
								},
								target: attribution.to_diagnostic_target()
							})?;
						}

						states.push_back((Some(attribution.to_owned()), value));

						return Ok(());
					}

					last_state
						.metadata
						.references
						.iter()
						.map(|reference| reference.resource)
						.collect()
				} else if let Some((size, metadata)) = self.game.get_metadata(resource) {
					if warn_on_identical
						&& size == (value.data.len() as u32)
						&& metadata == value.metadata
						&& self.game.get_data(resource)? == value.data
					{
						// No actual mutation to apply
						self.world.emit_diagnostic(Diagnostic {
							kind: DiagnosticKind::VanillaResourceAlreadyIdentical { resource },
							target: attribution.to_diagnostic_target()
						})?;

						let mut states = self
							.deployment
							.resource_states
							.get(&resource)
							.expect("No such resource is known")
							.lock()
							.await;

						states.push_back((Some(attribution.to_owned()), value));

						return Ok(());
					}

					metadata.references.iter().map(|reference| reference.resource).collect()
				} else {
					HashSet::new()
				};

				value
					.metadata
					.references
					.par_iter()
					.filter(|reference| !prev_refs.contains(&reference.resource))
					.try_for_each::<_, Result<_>>(|reference| {
						let id = reference.resource;

						if self.game.vanilla_resources.contains_key(&id)
							|| self.deployment.resource_states.contains_key(&id)
						{
							return Ok(());
						}

						// Resource is on deletion lists or doesn't exist
						if self.game.deleted_resources.contains_key(&id) {
							// Deleted resources are not implicitly ported
							if !self.deployment.restore_resources.contains_key(&id) {
								self.world.emit_diagnostic(Diagnostic {
									kind: DiagnosticKind::ReferencedResourceDeleted {
										resource: reference.resource,
										reference_type: reference.flags.reference_type
									},
									target: attribution.to_diagnostic_target()
								})?;
							}
						} else {
							// If it doesn't exist, we can't port it
							self.world.emit_diagnostic(Diagnostic {
								kind: DiagnosticKind::ReferencedResourceNonexistent {
									resource: reference.resource,
									reference_type: reference.flags.reference_type
								},
								target: attribution.to_diagnostic_target()
							})?;
						}

						Ok(())
					})?;

				let mut states = self
					.deployment
					.resource_states
					.get(&resource)
					.expect("No such resource is known")
					.lock()
					.await;

				if value.metadata.resource_type != "TEMP" && value.metadata.resource_type != "TBLU" {
					// Not much use for full history
					states.retain_back(5);
				}

				states.push_back((Some(attribution.to_owned()), value));
			}

			Mutation::AddServerSideContract { contract, data } => {
				let asset_id = Uuid::new_v4();
				self.deployment
					.server_side_assets
					.lock()
					.insert(asset_id, serde_json::to_vec(&data)?);
				self.deployment
					.server_side_data
					.lock()
					.contracts
					.insert(contract, asset_id);
			}

			Mutation::AddPackageDefinitionRoots { roots } => {
				let mut package_definition = self.deployment.package_definition.lock();

				let partitions = match self.game.version {
					GlacierGame::H1 => H2016Parser::parse(package_definition.as_bytes()),
					GlacierGame::H2 => HM2Parser::parse(package_definition.as_bytes()),
					GlacierGame::H3 => HM3Parser::parse(package_definition.as_bytes()),
					GlacierGame::FL => BondParser::parse(package_definition.as_bytes())
				}
				.wrap_err("Couldn't read packagedefinition")?;

				for root in roots {
					if partitions
						.iter()
						.any(|p| p.roots.iter().any(|x| x.uri().eq_ignore_ascii_case(&root)))
					{
						// Already in packagedefinition
						return Ok(());
					}

					let root_id = RuntimeID::try_from(
						root.parse::<ResourceID>()
							.wrap_err("Invalid resource ID")?
							.into_rrid_with_platform(
								if self.game.version == GlacierGame::FL { "" } else { "pc" },
								if self.game.version == GlacierGame::FL {
									PlatformTag::Pc
								} else {
									PlatformTag::None
								}
							)
					)?;

					if let Some((partition, _)) = self.game.vanilla_resources.get(&root_id) {
						let new = match self.game.version {
							GlacierGame::H1 => Regex::new(&format!(
								r"## --- (Chunk |DLC)(\d+) +{}\r?\n#(chunk|dlc) patchlevel=(\d+)\r?\n",
								regex::escape(partition.as_str())
							))?
							.replace(
								&package_definition,
								format!("## --- $1$2 {}\r\n#$3 patchlevel=$4\r\n{}\r\n", partition, root)
							),

							GlacierGame::H2 => Regex::new(&format!(
								r"// --- (Chunk|DLC) (\d+) +{}\r?\n@(chunk|dlc) patchlevel=(\d+)\r?\n",
								regex::escape(partition.as_str())
							))?
							.replace(
								&package_definition,
								format!("// --- $1 $2 {}\r\n@$3 patchlevel=$4\r\n{}\r\n", partition, root)
							),

							GlacierGame::H3 | GlacierGame::FL => Regex::new(&format!(
								r"@partition name={} parent=(.*?) type=(.*?) patchlevel=(\d+)\r?\n",
								regex::escape(partition.as_str())
							))?
							.replace(
								&package_definition,
								format!(
									"@partition name={} parent=$1 type=$2 patchlevel=$3\r\n{}\r\n",
									partition, root
								)
							)
						};

						*package_definition = new.into_owned();
					} else {
						self.deployment
							.new_roots
							.lock()
							.entry(attribution.mod_id.to_owned())
							.or_default()
							.push(root);
					}
				}
			}

			Mutation::RegisterWorldMapMetadata { id } => {
				self.deployment.world_map_metadata.lock().insert(id);
			}
		};
	}

	/// Patch thumbs/packagedefinition as necessary. Only to be used at the end of deployment, after the graph has been evaluated.
	#[try_fn]
	pub fn patch_configs(&mut self, patched_partitions: &[&str]) -> Result<()> {
		log::info!("Patching game");

		{
			let mut thumbs = self.deployment.thumbs.lock();

			if self.deployment.server_side_data.lock().dynamic_resources_disabled {
				log::debug!("Dynamic resources have been disabled to allow repository mods to work online.");

				if !thumbs.contains("ConsoleCmd OnlineResources_Disable 1") {
					*thumbs = thumbs.replace("[Hitman5]\n", "[Hitman5]\nConsoleCmd OnlineResources_Disable 1\n");
				}
			} else {
				*thumbs = thumbs.replace("[Hitman5]\nConsoleCmd OnlineResources_Disable 1\n", "[Hitman5]\n");
			}
		}

		{
			let mut package_definition = self.deployment.package_definition.lock();

			let partitions = match self.game.version {
				GlacierGame::H1 => H2016Parser::parse(package_definition.as_bytes()),
				GlacierGame::H2 => HM2Parser::parse(package_definition.as_bytes()),
				GlacierGame::H3 => HM3Parser::parse(package_definition.as_bytes()),
				GlacierGame::FL => BondParser::parse(package_definition.as_bytes())
			}
			.wrap_err("Couldn't read packagedefinition")?;

			*package_definition = if self.game.version == GlacierGame::H1 {
				let patched_partitions = patched_partitions
					.iter()
					.map(|partition| {
						partitions
							.iter()
							.position(|x| x.name.as_deref().is_some_and(|y| y == *partition))
							.ok_or_eyre("No such partition")
					})
					.collect::<Result<Vec<_>>>()?;

				let mut idx = 0;
				regex_replace_all!(
					r"patchlevel=([0-9]+)",
					&format!("## Patched by Simple Mod Framework.\r\n{package_definition}")
						.replace("patchlevel=99", "patchlevel=--"),
					|m: &str, p: &str| {
						idx += 1;
						if patched_partitions.contains(&(idx - 1)) {
							format!("patchlevel={}", p.parse::<usize>().unwrap() + 1)
						} else {
							m.to_owned()
						}
					}
				)
				.replace("patchlevel=--", "patchlevel=0")
				.to_string()
			} else {
				regex_replace_all!(
					r"patchlevel=([0-9]+)",
					&package_definition.replace("patchlevel=99", "patchlevel=--"),
					"patchlevel=100"
				)
				.replace("patchlevel=--", "patchlevel=0")
				.to_string()
			};
		}
	}

	/// Update the server side data and assets with the latest version of the repository, unlockables, story config and world map metadata files.
	/// Will not remove any existing assets, so shouldn't be called multiple times.
	#[try_fn]
	pub async fn update_server_side_data(&self) -> Result<()> {
		// Finalise unlockables
		if let Some(res) = self
			.deployment
			.resource_states
			.get(&if self.game.version == GlacierGame::FL {
				UNLOCKABLES_ID_FL
			} else {
				UNLOCKABLES_ID_WOA
			})
			&& let Some((_, res)) = res.lock().await.front()
		{
			let unlockables_data =
				glacier_bin1::deserialize::<EcoString>(&res.data).wrap_err("Couldn't parse unlockables")?;
			let asset_id = Uuid::new_v4();
			self.deployment
				.server_side_assets
				.lock()
				.insert(asset_id, unlockables_data.as_bytes().into());
			self.deployment.server_side_data.lock().unlockables = Some(asset_id);
		}

		// Finalise repository
		if let Some(res) = self.deployment.resource_states.get(&REPO_ID)
			&& let Some((_, res)) = res.lock().await.front()
		{
			if self.config.auto_disable_dynres {
				self.deployment.server_side_data.lock().dynamic_resources_disabled = true;
			}

			let asset_id = Uuid::new_v4();
			self.deployment
				.server_side_assets
				.lock()
				.insert(asset_id, res.data.to_owned());
			self.deployment.server_side_data.lock().repository = Some(asset_id);
		}

		// Finalise world map metadata
		let world_map_metadata = self.deployment.world_map_metadata.lock().to_owned();
		for res in world_map_metadata {
			if let Some(res) = self.deployment.resource_states.get(&res)
				&& let Some((_, res)) = res.lock().await.front()
			{
				let scene = serde_json::from_slice::<serde_json::Value>(&res.data)
					.wrap_err("World map metadata file was invalid JSON")?
					.get("scene")
					.ok_or_eyre("World map metadata file had no scene property")?
					.as_str()
					.ok_or_eyre("World map metadata file scene property was not string")?
					.to_owned();

				let asset_id = Uuid::new_v4();
				self.deployment
					.server_side_assets
					.lock()
					.insert(asset_id, res.data.to_owned());
				self.deployment
					.server_side_data
					.lock()
					.world_map_metadata
					.insert(scene, asset_id);
			}
		}

		// Finalise storyconfig
		if let Some(res) = self.deployment.resource_states.get(&rid!(
			"[assembly:/_pro/online/default/cloudstorage/resources/storyconfig.json].pc_json"
		)) && let Some((_, res)) = res.lock().await.front()
		{
			let asset_id = Uuid::new_v4();
			self.deployment
				.server_side_assets
				.lock()
				.insert(asset_id, res.data.to_owned());
			self.deployment.server_side_data.lock().story_config = Some(asset_id);
		}
	}
}

impl<W: World + Progress + Output> State<W> {
	/// Check for resource leaks, finalise server-side data, resolve partitions, patch configs and emit output files.
	#[try_fn]
	#[instrument(skip_all)]
	pub async fn finish(
		mut self
	) -> Result<(
		Arc<Config>,
		Arc<GameContext>,
		Arc<W>,
		HashMap<String, HashMap<String, i64>>,
		ServerSideData,
		HashMap<Uuid, Vec<u8>>
	)> {
		let leaks = self
			.deployment
			.resource_states
			.iter_mut()
			.filter_map(|(x, y)| {
				let states = Arc::get_mut(y).unwrap().get_mut();
				(states.len() != 1).then_some(format!("{x:?}"))
			})
			.collect_vec();

		if !leaks.is_empty() {
			intentional_halt!(format!(
				"Resource leak detected! {} resource{} been leaked: {}",
				leaks.len(),
				if leaks.len() > 1 { "s have" } else { " has" },
				leaks.join(", ")
			));
		}

		self.update_server_side_data().await?;

		log::info!("Resolving resources");
		let partitions = self.resolve_partitions().await?;

		self.patch_configs(
			&partitions
				.iter()
				.map(|(_, x, _, _)| x.as_str())
				.filter(|x| !x.starts_with("smfpart"))
				.collect_vec()
		)?;

		log::info!("Generating RPKGs");
		self.emit_rpkgs(partitions)?;

		self.world.emit_thumbs(self.deployment.thumbs.into_inner())?;
		self.world
			.emit_package_definition(self.deployment.package_definition.into_inner())?;

		(
			self.config,
			self.game,
			self.world,
			self.deployment.enums,
			self.deployment.server_side_data.into_inner(),
			self.deployment.server_side_assets.into_inner()
		)
	}
}

#[derive(
	Serialize, Deserialize, Debug, Clone, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize, better_rune_derive::Any,
)]
#[rune(item = ::simple_mod_framework)]
#[rune_derive(DEBUG_FMT, CLONE)]
pub enum Mutation {
	#[rune(constructor)]
	SetResourceValue {
		#[rune(get, set)]
		resource: RuntimeID,

		#[rune(get, set)]
		value: ResourceState
	},

	#[rune(constructor)]
	AddServerSideContract {
		#[rune(get, set)]
		contract: String,

		#[rkyv(with = AsSerde)]
		#[rune(get, set)]
		data: JsonValue
	},

	#[rune(constructor)]
	AddPackageDefinitionRoots {
		#[rune(get, set)]
		roots: Vec<String>
	},

	#[rune(constructor)]
	RegisterWorldMapMetadata {
		#[rune(get, set)]
		id: RuntimeID
	}
}
