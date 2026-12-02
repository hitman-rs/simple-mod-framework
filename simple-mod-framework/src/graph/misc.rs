use std::{hash::Hash, io::Cursor, str::FromStr, sync::Arc};

use color_eyre::eyre::{OptionExt, Result, WrapErr, bail, eyre};
use ecow::EcoString;
use glacier_commons::{
	game::GlacierGame,
	metadata::{ReferenceFlags, ReferenceType, ResourceMetadata, ResourceReference, RuntimeID},
	resource_type
};
use glacier_formats::{
	material::{MaterialEntity, MaterialInstance},
	sdef::SoundDefinitions,
	texture::{InterpretAs, RenderFormat, TextureMetadata, TextureType},
	wwev::WwiseEvent
};
use glacier_texture::pack::TextureMapBuilder;
use rkyv::rancor;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use simple_mod_framework_core::utils::ResultExt;
use simple_mod_framework_types::VersionPlatform;
use tryvial::try_fn;
use velcro::vec;
use xot::Xot;
use xxhash_rust::xxh3::{Xxh3Default, xxh3_64};

use crate::{
	analysis::{ANALYSERS, Analyser},
	graph::{Attribution, GraphOperation, RUNE_OPERATIONS, RuneOperation, rune_operation},
	register_operation,
	state::{Mutation, ResourceState, State},
	utils::ResultArtifacts,
	world::World
};

#[derive(Serialize, Deserialize, Clone, Debug, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct OverwriteMaterial {
	#[rune(get, set)]
	pub data: MaterialInstance
}

register_operation!(OverwriteMaterial);

impl GraphOperation for OverwriteMaterial {
	fn get_required(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![]
	}

	fn get_affected(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.data.id]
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

	#[try_fn]
	async fn evaluate(self, _: Attribution, _: Arc<State<impl World>>) -> Result<Vec<Mutation>> {
		let id = self.data.id;

		let (data, metadata) = self
			.data
			.generate()
			.wrap_err("Couldn't generate material data")
			.intentional()?;

		vec![Mutation::SetResourceValue {
			resource: id,
			value: ResourceState { metadata, data }
		}]
	}
}

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_MATERIAL: Analyser = Analyser {
	file_type: "material.json",
	analyse: |_, _, _, _, _, file_contents| {
		let data: MaterialInstance = serde_json::from_slice(&file_contents)
			.wrap_err("Material JSON was not valid")
			.intentional()?;

		Ok(vec![OverwriteMaterial { data }.into()])
	}
};

#[derive(Serialize, Deserialize, Clone, Debug, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct OverwriteMaterialEntity {
	#[rune(get, set)]
	pub data: MaterialEntity
}

register_operation!(OverwriteMaterialEntity);

impl GraphOperation for OverwriteMaterialEntity {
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

	#[try_fn]
	async fn evaluate(self, _: Attribution, _: Arc<State<impl World>>) -> Result<Vec<Mutation>> {
		let (factory, blueprint) = (self.data.factory, self.data.blueprint);
		let ((fac_data, fac_meta), (blu_data, blu_meta)) = self
			.data
			.generate()
			.wrap_err("Couldn't generate material entity data")
			.intentional()?;

		vec![
			Mutation::SetResourceValue {
				resource: factory,
				value: ResourceState {
					metadata: fac_meta,
					data: fac_data
				}
			},
			Mutation::SetResourceValue {
				resource: blueprint,
				value: ResourceState {
					metadata: blu_meta,
					data: blu_data
				}
			},
		]
	}
}

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_MATERIAL_ENTITY: Analyser = Analyser {
	file_type: "material.entity.json",
	analyse: |_, _, _, _, _, file_contents| {
		let data: MaterialEntity = serde_json::from_slice(&file_contents)
			.wrap_err("Material entity JSON was not valid")
			.intentional()?;

		Ok(vec![OverwriteMaterialEntity { data }.into()])
	}
};

#[derive(Serialize, Deserialize, Clone, Debug, Hash, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct OverwriteTexture {
	#[rune(get, set)]
	pub text: RuntimeID,

	#[rune(get, set)]
	pub texd: Option<RuntimeID>,

	#[serde(with = "serde_bytes")]
	#[rune(get, set)]
	pub data: Vec<u8>,

	#[rune(get, set, as_into = String)]
	pub data_extension: EcoString,

	#[rune(get, set)]
	pub metadata: (TextureType, RenderFormat, InterpretAs)
}

register_operation!(OverwriteTexture);

impl GraphOperation for OverwriteTexture {
	fn get_required(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![]
	}

	fn get_affected(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		[Some(self.text), self.texd].into_iter().flatten().collect()
	}

	fn get_hash(&self) -> u64 {
		let mut hasher = Xxh3Default::new();
		self.hash(&mut hasher);
		hasher.digest()
	}

	#[try_fn]
	async fn evaluate(self, _: Attribution, state: Arc<State<impl World>>) -> Result<Vec<Mutation>> {
		let texture_map = match self.data_extension.as_ref() {
			"dds" => TextureMapBuilder::from_dds(Cursor::new(&self.data)),
			"png" => TextureMapBuilder::from_dynamic_image(
				image::load_from_memory_with_format(
					&self.data,
					match self.data_extension.as_ref() {
						"png" => image::ImageFormat::Png,
						_ => unreachable!()
					}
				)
				.wrap_err("Invalid image")?
			),
			_ => bail!("Unknown image format {}", self.data_extension)
		}
		.wrap_err("Failed to create TextureMapBuilder from image data")?
		.with_mipblock1(self.texd.is_some())
		.with_format(self.metadata.1.into())
		.texture_type(self.metadata.0.into())
		.interpret_as(self.metadata.2.into())
		.build(state.game.version.into())
		.wrap_err("Failed to build TextureMap from image data")?;

		let text_data = texture_map.pack_to_vec().wrap_err("Failed to pack TEXT data")?;

		let texd_data = if texture_map.has_mipblock1() {
			Some(
				texture_map
					.mipblock1()
					.ok_or_eyre("Failed to retrieve TEXD data from TextureMap")?
					.pack_to_vec(state.game.version.into())
					.wrap_err("Failed to pack TEXD data")?
			)
		} else {
			None
		};

		let text_mutation = Mutation::SetResourceValue {
			resource: self.text,
			value: ResourceState {
				metadata: ResourceMetadata {
					id: self.text,
					resource_type: resource_type!("TEXT"),
					compressed: ResourceMetadata::infer_compressed(resource_type!("TEXT")),
					scrambled: ResourceMetadata::infer_scrambled(resource_type!("TEXT")),
					references: if let Some(texd) = self.texd {
						vec![ResourceReference {
							resource: texd,
							flags: ReferenceFlags {
								reference_type: ReferenceType::Weak,
								..Default::default()
							}
						}]
					} else {
						vec![]
					}
				},
				data: text_data
			}
		};

		if let Some(texd) = self.texd
			&& let Some(texd_data) = texd_data
		{
			vec![
				text_mutation,
				Mutation::SetResourceValue {
					resource: texd,
					value: ResourceState {
						metadata: ResourceMetadata {
							id: texd,
							resource_type: resource_type!("TEXD"),
							compressed: ResourceMetadata::infer_compressed(resource_type!("TEXD")),
							scrambled: ResourceMetadata::infer_scrambled(resource_type!("TEXD")),
							references: vec![]
						},
						data: texd_data
					}
				},
			]
		} else {
			vec![text_mutation]
		}
	}
}
#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_TEXTURE: Analyser = Analyser {
	file_type: "texture.json",
	analyse: |world, _, mod_id, _, file, file_contents| {
		let (data_path, data) = ["dds", "png"]
			.into_iter()
			.map(|ext| file.with_extension(ext))
			.find_map(|p| world.read_mod_file(mod_id, &p).ok().map(|x| (p, x)))
			.ok_or_eyre("Couldn't read any associated image file")?;

		let metadata: TextureMetadata = serde_json::from_slice(&file_contents)
			.wrap_err("Texture metadata JSON was not valid")
			.intentional()?;

		Ok(vec![
			OverwriteTexture {
				text: metadata.text,
				texd: metadata.texd,
				data,
				data_extension: data_path.extension().unwrap().into(),
				metadata: (metadata.texture_type, metadata.format, metadata.interpret_as)
			}
			.into(),
		])
	}
};

#[derive(Serialize, Deserialize, Clone, Debug, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct OverwriteSFX {
	#[rune(get, set)]
	pub id: RuntimeID,

	#[rune(get, set)]
	pub wem_id: u32,

	#[serde(with = "serde_bytes")]
	#[rune(get, set)]
	pub data: Vec<u8>
}

register_operation!(OverwriteSFX);

impl GraphOperation for OverwriteSFX {
	fn get_required(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.id]
	}

	fn get_affected(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.id]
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

	#[try_fn]
	async fn evaluate(self, attribution: Attribution, state: Arc<State<impl World>>) -> Result<Vec<Mutation>> {
		let sfx = state.get_resource(self.id).await?;

		log::trace!(target: attribution.source.as_str(), "Parsing WWEV");

		let mut evt =
			WwiseEvent::parse(state.game.version, &sfx.data, &sfx.metadata).wrap_err("Couldn't parse SFX data")?;

		evt.non_streamed
			.iter_mut()
			.find(|x| x.wem_id == self.wem_id)
			.ok_or_else(|| eyre!("No (non-streamed) audio object with the WEM ID {}", self.wem_id))
			.intentional()?
			.data = self.data;

		log::trace!(target: attribution.source.as_str(), "Serialising WWEV");

		let (data, metadata) = evt.generate(state.game.version);

		vec![Mutation::SetResourceValue {
			resource: self.id,
			value: ResourceState { metadata, data }
		}]
	}
}

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_SFX: Analyser = Analyser {
	file_type: "sfx.wem",
	analyse: |_, _, _, _, file, file_contents| {
		Ok(vec![
			OverwriteSFX {
				id: RuntimeID::from_str(
					file.file_name()
						.unwrap()
						.split('.')
						.next()
						.unwrap()
						.split('~')
						.next()
						.ok_or_eyre("sfx.wem filename must follow format RuntimeID~wemID")
						.intentional()?
				)?,
				wem_id: file
					.file_name()
					.unwrap()
					.split('.')
					.next()
					.unwrap()
					.split('~')
					.nth(1)
					.ok_or_eyre("sfx.wem filename must follow format RuntimeID~wemID")
					.intentional()?
					.to_owned()
					.parse()?,
				data: file_contents
			}
			.into(),
		])
	}
};

#[derive(Serialize, Deserialize, Clone, Debug, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct OverwriteSoundDefinitions {
	#[rune(get, set)]
	pub data: SoundDefinitions
}

register_operation!(OverwriteSoundDefinitions);

impl GraphOperation for OverwriteSoundDefinitions {
	fn get_required(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![]
	}

	fn get_affected(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.data.id]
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

	#[try_fn]
	async fn evaluate(self, _: Attribution, state: Arc<State<impl World>>) -> Result<Vec<Mutation>> {
		let id = self.data.id;
		let (data, metadata) = self.data.generate(state.game.version)?;

		vec![Mutation::SetResourceValue {
			resource: id,
			value: ResourceState { metadata, data }
		}]
	}
}

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_SOUNDDEFS: Analyser = Analyser {
	file_type: "sounddefs.json",
	analyse: |_, _, _, _, _, file_contents| {
		let data: SoundDefinitions = serde_json::from_slice(&file_contents)
			.wrap_err("Sound definitions JSON was not valid")
			.intentional()?;

		Ok(vec![OverwriteSoundDefinitions { data }.into()])
	}
};

#[derive(Serialize, Deserialize, Clone, Debug, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct PatchSoundDefinitions {
	#[rune(get, set)]
	pub data: SoundDefinitions
}

register_operation!(PatchSoundDefinitions);

impl GraphOperation for PatchSoundDefinitions {
	fn get_required(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.data.id]
	}

	fn get_affected(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.data.id]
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

	#[try_fn]
	async fn evaluate(self, attribution: Attribution, state: Arc<State<impl World>>) -> Result<Vec<Mutation>> {
		let sdef = state.get_resource(self.data.id).await?;

		log::trace!(target: attribution.source.as_str(), "Parsing SDEF");

		let mut sdef = SoundDefinitions::parse(state.game.version, &sdef.data, &sdef.metadata)
			.wrap_err("Couldn't parse SDEF data")?;

		if let Some(name) = self.data.name {
			sdef.name = Some(name);
		}

		sdef.definitions.extend(self.data.definitions);

		log::trace!(target: attribution.source.as_str(), "Serialising SDEF");

		let (data, metadata) = sdef.generate(state.game.version)?;

		vec![Mutation::SetResourceValue {
			resource: self.data.id,
			value: ResourceState { metadata, data }
		}]
	}
}

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_SOUNDDEFS_PATCH: Analyser = Analyser {
	file_type: "sounddefs.patch.json",
	analyse: |_, _, _, _, _, file_contents| {
		let data: SoundDefinitions = serde_json::from_slice(&file_contents)
			.wrap_err("Sound definitions JSON was not valid")
			.intentional()?;

		Ok(vec![PatchSoundDefinitions { data }.into()])
	}
};

#[derive(Serialize, Deserialize, Clone, Debug, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor_fn = Self::rune_construct, install_with = Self::rune_install)]
pub struct OverwriteBehaviorTree {
	#[rune(get, set)]
	pub id: RuntimeID,

	pub data: Value
}

impl OverwriteBehaviorTree {
	fn rune_construct(id: RuntimeID, data: rune::Value) -> Self {
		Self {
			id,
			data: serde_json::to_value(data).unwrap_or(Value::Null)
		}
	}

	#[try_fn]
	fn rune_install(module: &mut rune::Module) -> Result<(), rune::ContextError> {
		module.field_function(&rune::runtime::Protocol::GET, "data", |s: &Self| -> rune::Value {
			serde_json::from_value(s.data.to_owned()).unwrap()
		})?;

		module.field_function(&rune::runtime::Protocol::SET, "data", |s: &mut Self, v: rune::Value| {
			s.data = serde_json::to_value(v).unwrap_or(Value::Null);
		})?;
	}
}

register_operation!(OverwriteBehaviorTree);

impl GraphOperation for OverwriteBehaviorTree {
	fn get_required(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![]
	}

	fn get_affected(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.id]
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

	#[try_fn]
	async fn evaluate(self, _: Attribution, state: Arc<State<impl World>>) -> Result<Vec<Mutation>> {
		vec![Mutation::SetResourceValue {
			resource: self.id,
			value: ResourceState {
				metadata: ResourceMetadata {
					id: self.id,
					resource_type: resource_type!("AIBZ"),
					compressed: ResourceMetadata::infer_compressed(resource_type!("AIBZ")),
					scrambled: ResourceMetadata::infer_scrambled(resource_type!("AIBZ")),
					references: vec![]
				},
				data: match state.game.version {
					GlacierGame::H1 => glacier_bin1::serialize(
						&serde_json::from_value::<hitman_behavior::h1::BehaviorTree>(self.data)
							.wrap_err("Couldn't parse behavior tree")
							.intentional()?
							.into_raw()
							.intentional()?
					)?,

					GlacierGame::H2 => glacier_bin1::serialize(
						&serde_json::from_value::<hitman_behavior::h2::BehaviorTree>(self.data)
							.wrap_err("Couldn't parse behavior tree")
							.intentional()?
							.into_raw()
							.intentional()?
					)?,

					GlacierGame::H3 => glacier_bin1::serialize(
						&serde_json::from_value::<hitman_behavior::h3::BehaviorTree>(self.data)
							.wrap_err("Couldn't parse behavior tree")
							.intentional()?
							.into_raw()
							.intentional()?
					)?,

					_ => bail!("Behavior trees are not supported in this game version")
				}
			}
		}]
	}
}

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_BEHAVIOR_TREE: Analyser = Analyser {
	file_type: "behavior.txt",
	analyse: |_, game, _, attribution, file, file_contents| {
		let data = String::from_utf8(file_contents)?;

		let (id, data) = data
			.split_once("---")
			.ok_or_eyre("Behavior tree must contain '---' separating ID and data")
			.intentional()?;

		let (id, data) = (id.trim(), data.trim());

		if game.version == GlacierGame::FL {
			log::debug!(target: attribution, "Skipping content file {} as behavior trees are not valid for current game", file.as_str());
			return Ok(vec![]);
		}

		Ok(vec![
			OverwriteBehaviorTree {
				id: RuntimeID::from_str(id)?,
				data: match game.version {
					GlacierGame::H1 => {
						serde_json::to_value(&hitman_behavior::h1::BehaviorTree::from_pseudocode(data).intentional()?)?
					}

					GlacierGame::H2 => {
						serde_json::to_value(&hitman_behavior::h2::BehaviorTree::from_pseudocode(data).intentional()?)?
					}

					GlacierGame::H3 => {
						serde_json::to_value(&hitman_behavior::h3::BehaviorTree::from_pseudocode(data).intentional()?)?
					}

					_ => bail!("Behavior trees are not supported in this game version")
				}
			}
			.into(),
		])
	}
};

#[derive(Serialize, Deserialize, Clone, Debug, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct OverwriteAspectEntity {
	#[rune(get, set)]
	pub factory: RuntimeID,

	#[rune(get, set)]
	pub blueprint: RuntimeID,

	#[rune(get, set)]
	pub resources: Vec<(RuntimeID, RuntimeID)>
}

register_operation!(OverwriteAspectEntity);

impl GraphOperation for OverwriteAspectEntity {
	fn get_required(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![]
	}

	fn get_affected(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.factory, self.blueprint]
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

	// Some aspect entities have shared blueprints, so this will warn for the blueprint being unmodified
	fn warn_on_identical(&self) -> bool {
		false
	}

	#[try_fn]
	async fn evaluate(self, _: Attribution, _: Arc<State<impl World>>) -> Result<Vec<Mutation>> {
		vec![
			Mutation::SetResourceValue {
				value: ResourceState {
					metadata: ResourceMetadata {
						id: self.factory,
						resource_type: resource_type!("ASET"),
						compressed: ResourceMetadata::infer_compressed(resource_type!("ASET")),
						scrambled: ResourceMetadata::infer_scrambled(resource_type!("ASET")),
						references: self
							.resources
							.iter()
							.map(|(x, _)| ResourceReference {
								resource: *x,
								flags: Default::default()
							})
							.chain(std::iter::once(ResourceReference {
								resource: self.blueprint,
								flags: Default::default()
							}))
							.collect()
					},
					data: (0..=self.resources.len())
						.flat_map(|idx| (idx as u32).to_le_bytes())
						.collect()
				},
				resource: self.factory
			},
			Mutation::SetResourceValue {
				value: ResourceState {
					metadata: ResourceMetadata {
						id: self.blueprint,
						resource_type: resource_type!("ASEB"),
						compressed: ResourceMetadata::infer_compressed(resource_type!("ASEB")),
						scrambled: ResourceMetadata::infer_scrambled(resource_type!("ASEB")),
						references: self
							.resources
							.iter()
							.map(|(_, y)| ResourceReference {
								resource: *y,
								flags: Default::default()
							})
							.collect()
					},
					data: (0..self.resources.len())
						.flat_map(|idx| (idx as u32).to_le_bytes())
						.collect()
				},
				resource: self.blueprint
			},
		]
	}
}

#[derive(Serialize, Deserialize)]
pub struct AspectEntity {
	factory: RuntimeID,
	blueprint: RuntimeID,
	resources: Vec<AspectResource>
}

#[derive(Serialize, Deserialize)]
pub struct AspectResource {
	factory: RuntimeID,
	blueprint: RuntimeID
}

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_ASPECT: Analyser = Analyser {
	file_type: "aspect.entity.json",
	analyse: |_, _, _, _, _, file_contents| {
		let data: AspectEntity = serde_json::from_slice(&file_contents)
			.wrap_err("Aspect entity JSON was not valid")
			.intentional()?;

		Ok(vec![
			OverwriteAspectEntity {
				factory: data.factory,
				blueprint: data.blueprint,
				resources: data.resources.into_iter().map(|x| (x.factory, x.blueprint)).collect()
			}
			.into(),
		])
	}
};

#[derive(Serialize, Deserialize, Clone, Debug, better_rune_derive::Any)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct ApplyXMLPatch {
	#[rune(get, set)]
	pub id: RuntimeID,

	#[rune(get, set, as_into = String)]
	pub data: EcoString
}

register_operation!(ApplyXMLPatch);

impl GraphOperation for ApplyXMLPatch {
	fn get_required(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.id]
	}

	fn get_affected(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.id]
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

	#[try_fn]
	async fn evaluate(self, _: Attribution, state: Arc<State<impl World>>) -> Result<Vec<Mutation>> {
		let ResourceState {
			metadata,
			data: res_data
		} = state.get_resource(self.id).await?.to_owned();

		let res_data = String::from_utf8(res_data).wrap_err("Resource to patch was not valid UTF-8")?;

		vec![Mutation::SetResourceValue {
			resource: self.id,
			value: ResourceState {
				metadata,
				data: rfc5261::apply_patch(&res_data, &self.data)
					.wrap_err("Failed to apply XML patch")
					.intentional()
					.with_artifacts(|| {
						vec![
							("Patch being applied".into(), self.data.as_bytes().into()),
							("Resource to patch".into(), res_data.as_bytes().into()),
						]
					})?
					.into_bytes()
			}
		}]
	}
}

#[linkme::distributed_slice(ANALYSERS)]
static ANALYSE_XMLPATCH: Analyser = Analyser {
	file_type: "XMLB.patch.xml",
	analyse: |_, _, _, _, _, file_contents| {
		let mut xot = Xot::new();

		let data = EcoString::from(
			str::from_utf8(&file_contents)
				.wrap_err("File contents were not valid UTF-8")
				.intentional()?
		);

		let patch = xot.parse(&data).wrap_err("XML patch was not valid XML").intentional()?;

		let target = xot.add_name("target");
		let id: RuntimeID = xot
			.get_attribute(xot.document_element(patch).intentional()?, target)
			.ok_or_eyre("XML patch must have a 'target' attribute on the root element")
			.intentional()?
			.parse()
			.wrap_err("XML patch target was invalid")
			.intentional()?;

		Ok(vec![ApplyXMLPatch { id, data }.into()])
	}
};

#[derive(
	Serialize, Deserialize, Clone, Debug, better_rune_derive::Any, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize,
)]
#[rune(item = ::simple_mod_framework::graph)]
#[rune(constructor)]
pub struct OverwriteRawResource {
	#[rune(get, set)]
	pub id: RuntimeID,

	#[rune(get, set)]
	pub data: ResourceState
}

register_operation!(OverwriteRawResource);

impl GraphOperation for OverwriteRawResource {
	fn should_cache(&self) -> bool {
		false
	}

	fn get_required(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![]
	}

	fn get_affected(&self, _: VersionPlatform) -> Vec<RuntimeID> {
		vec![self.id]
	}

	fn get_hash(&self) -> u64 {
		xxh3_64(&rkyv::to_bytes::<rancor::BoxedError>(self).expect("Couldn't serialise operation"))
	}

	#[try_fn]
	async fn evaluate(self, _: Attribution, _: Arc<State<impl World>>) -> Result<Vec<Mutation>> {
		vec![Mutation::SetResourceValue {
			resource: self.id,
			value: self.data
		}]
	}
}
