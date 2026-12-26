use std::{
	fmt::Debug,
	fs,
	path::{Path, PathBuf},
	sync::Arc
};

use color_eyre::eyre::{OptionExt, Result, WrapErr, bail, eyre};
use ecow::EcoString;
use fn_wrap_err::wrap_err;
use glacier_base::encryption::xtea::{Xtea, XteaConfig};
use glacier_commons::{
	game::{GamePlatform, GlacierGame},
	metadata::{LanguageCode, ResourceMetadata, RuntimeID},
	rid
};
use glacier_ini::{IniFileSystem, ini_file::IniFile};
use identity_hash::BuildIdentityHasher;
use itertools::Itertools;
use lazy_regex::{regex_captures, regex_captures_iter, regex_is_match};
use rayon::iter::{IndexedParallelIterator, IntoParallelRefIterator, ParallelIterator};
use relative_path::{PathExt, RelativePath, RelativePathBuf};
use rpkg_rs::resource::{
	partition_manager::{PartitionManager, PartitionManagerPar},
	pdefs::{
		PackageDefinitionParser, PackageDefinitionSource, PartitionId, PartitionType, bond_parser::BondParser,
		h2016_parser::H2016Parser, hm2_parser::HM2Parser, hm3_parser::HM3Parser
	},
	resource_partition::{PatchId, ResourcePartition},
	runtime_resource_id::RuntimeResourceID
};
use serde_json::Deserializer;
use simple_mod_framework_types::{Game, HashMap, Manifest, ModID, PapayaMap, Platform, VersionPlatform};
use tonytools::sweet::{SweetContext, SweetOptions, UnknownLanguages, hashlist::SweetHashList};
use tracing::instrument;
use tryvial::try_fn;
use walkdir::WalkDir;

use crate::{
	CLEAN_PACKAGE_DEFINITION, FL_VERSION, GAME_HASHES, H3_VERSION,
	diagnostics::{Diagnostic, DiagnosticKind, DiagnosticTarget},
	intentional_halt,
	utils::{ResultExt, format_json},
	world::{Diagnostics, Mods, ModsWritable, Output}
};

pub const REPO_ID: RuntimeID = rid!("[assembly:/repository/pro.repo].pc_repo");

pub const UNLOCKABLES_ID_WOA: RuntimeID =
	rid!("[assembly:/_pro/online/default/offlineconfig/config.unlockables].pc_unlockables");

pub const UNLOCKABLES_ID_FL: RuntimeID =
	rid!("[assembly:/_knt/online/default/offlineconfig/config.unlockables].unlockables");

/// Information and loaded files of a game instance.
/// Immutable and can be reused between deployments.
pub struct GameContext {
	pub version: GlacierGame,

	pub platform: Platform,

	/// An MD5 hash of the game executable (or game config, if Microsoft).
	pub hash: String,

	/// The Retail folder.
	pub retail_path: PathBuf,

	/// The Runtime folder.
	pub runtime_path: PathBuf,

	/// The base game `packagedefinition.txt` contents.
	pub clean_package_definition: String,

	/// The `rpkg-rs` partition manager.
	pub game_files: PartitionManager,

	/// The available locales in the game.
	pub languages: Vec<LanguageCode>,

	/// Map of resources to the first partition they appear in.
	pub vanilla_resources: HashMap<RuntimeID, (EcoString, PatchId), BuildIdentityHasher<u64>>,

	/// Map of deleted resources to the first partition they appear in. Does not include resources that are present (non-deleted) elsewhere.
	pub deleted_resources: HashMap<RuntimeID, (EcoString, PatchId), BuildIdentityHasher<u64>>,

	pub partition_indices: HashMap<EcoString, usize>
}

impl GameContext {
	#[try_fn]
	pub fn from_partition_manager(
		game: Game,
		runtime_path: PathBuf,
		clean_package_definition: String,
		game_files: PartitionManager,
		languages: Vec<LanguageCode>
	) -> Result<Self> {
		if let Some(x) = game_files.partitions.iter().find(|p| p.partition_info().name.is_none()) {
			intentional_halt!(format!(
				"Partition {} has no name. Verify your game files, and if this keeps happening, report the issue.",
				x.partition_info().id
			));
		}

		let partition_names = game_files
			.partitions
			.iter()
			.map(|p| EcoString::from(p.partition_info().name.as_deref().unwrap()))
			.collect::<Vec<_>>();

		let partition_indices = partition_names
			.iter()
			.enumerate()
			.map(|(idx, name)| (name.to_owned(), idx))
			.collect::<HashMap<_, _>>();

		let (vanilla_resources, deleted_resources) =
			rayon::join(
				|| {
					let _span = tracing::info_span!("Caching vanilla resources").entered();

					game_files
						.partitions
						.par_iter()
						.enumerate()
						.rev()
						.flat_map_iter(|(idx, partition)| {
							let name = &partition_names[idx];
							partition.latest_resources().into_iter().map(move |(info, patch_id)| {
								Ok(((*info.rrid()).try_into()?, (name.to_owned(), patch_id)))
							})
						})
						.collect::<Result<HashMap<_, _, _>>>()
				},
				|| {
					let _span = tracing::info_span!("Caching deleted resources").entered();

					game_files
						.partitions
						.par_iter()
						.enumerate()
						.rev()
						.flat_map_iter(|(idx, partition)| {
							let name = &partition_names[idx];
							partition.removed_resources().into_iter().map(move |(info, patch_id)| {
								Ok(((*info.rrid()).try_into()?, (name.to_owned(), patch_id)))
							})
						})
						.collect::<Result<HashMap<_, _, _>>>()
				}
			);

		let (vanilla_resources, mut deleted_resources) = (vanilla_resources?, deleted_resources?);
		deleted_resources.retain(|id, _| !vanilla_resources.contains_key(id));

		Self {
			version: game.version,
			platform: game.platform,
			hash: game.hash,
			retail_path: game.path,
			runtime_path,
			clean_package_definition,
			game_files,
			languages,
			vanilla_resources,
			deleted_resources,
			partition_indices
		}
	}

	pub fn from_game(game: Game, world: &impl Diagnostics, clear_mods: bool) -> Result<Self> {
		let (runtime_path, clean_package_definition, game_files, languages) =
			load_game_files(world, &game.path, game.version, clear_mods)?;

		Self::from_partition_manager(game, runtime_path, clean_package_definition, game_files, languages)
	}

	pub fn to_rrid_u64(&self, id: RuntimeID) -> u64 {
		id.as_u64_for(GamePlatform::PC)
	}

	pub fn to_rrid(&self, id: RuntimeID) -> RuntimeResourceID {
		self.to_rrid_u64(id).into()
	}

	pub fn get_partition(&self, name: &str) -> Option<&ResourcePartition> {
		self.partition_indices
			.get(name)
			.copied()
			.and_then(|idx| self.game_files.partitions.get(idx))
	}

	#[try_fn]
	pub fn get_metadata(&self, id: RuntimeID) -> Option<(u32, ResourceMetadata)> {
		if let Some((partition, patch_id)) = self.vanilla_resources.get(&id)
			&& let Some(partition) = self.get_partition(partition)
		{
			let res_info = partition.packages[patch_id].resources().get(&self.to_rrid(id))?;
			(
				res_info.size(),
				ResourceMetadata::from_rpkg_rs(res_info, &self.languages).ok()?
			)
		} else {
			return None;
		}
	}

	#[try_fn]
	pub fn get_data(&self, id: RuntimeID) -> Result<Vec<u8>> {
		if let Some((partition, patch_id)) = self.vanilla_resources.get(&id)
			&& let Some(partition) = self.get_partition(partition)
		{
			partition.packages[patch_id]
				.read_resource(&self.to_rrid(id))
				.context("Couldn't extract resource using rpkg-rs")?
		} else {
			bail!("No such resource in vanilla game");
		}
	}

	#[try_fn]
	#[wrap_err("Couldn't extract resource {id}")]
	pub fn extract(&self, id: RuntimeID) -> Result<(ResourceMetadata, Vec<u8>)> {
		if let Some((partition, patch_id)) = self.vanilla_resources.get(&id)
			&& let Some(partition) = self.get_partition(partition)
		{
			let rpkg = &partition.packages[patch_id];
			let id = self.to_rrid(id);

			(
				ResourceMetadata::from_rpkg_rs(
					rpkg.resources().get(&id).ok_or_eyre("Resource not found in RPKG")?,
					&self.languages
				)?,
				rpkg.read_resource(&id)
					.context("Couldn't extract resource using rpkg-rs")?
			)
		} else {
			bail!("No such resource in vanilla game");
		}
	}

	/// The SweetContext every SMF language operation uses. It is comprised of this game's languages,
	/// with unknown languages being dropped instead of throwing an error (same leniency as v1). Warnings are not handled by default.
	pub fn sweet_context<'a>(&'a self, hash_list: &'a SweetHashList) -> SweetContext<'a> {
		SweetContext::new(hash_list, self.version, &self.languages).with_options(SweetOptions {
			unknown_languages: UnknownLanguages::Drop,
			..Default::default()
		})
	}
}

impl From<&GameContext> for VersionPlatform {
	fn from(value: &GameContext) -> Self {
		VersionPlatform {
			version: value.version,
			platform: value.platform
		}
	}
}

#[try_fn]
#[instrument(skip_all)]
pub fn detect_game(path: impl Into<PathBuf>) -> Result<Option<Game>> {
	let path = path.into();

	if path.join("HITMAN3.exe").exists() {
		let hash = format!(
			"{:x}",
			md5::compute(if path.join("Runtime").join("chunk0.rpkg").exists() {
				fs::read(path.join("..").join("MicrosoftGame.Config")).wrap_err("Couldn't read game config")?
			} else {
				fs::read(path.join("HITMAN3.exe")).wrap_err("Couldn't read game EXE")?
			})
		);

		let Some(platform) = GAME_HASHES.get(&*hash) else {
			intentional_halt!(format!(
				"Unrecognised game version. This version of SMF is designed for version {H3_VERSION} of HITMAN 3. If \
				 the game has recently updated, the framework will need to be patched by its developers. If you're \
				 using a pirated or cracked version of the game, that's the problem."
			));
		};

		Some(Game {
			version: platform.version,
			platform: platform.platform,
			hash,
			path
		})
	} else if path.join("007FirstLight.exe").exists() {
		let hash = format!(
			"{:x}",
			md5::compute(fs::read(path.join("007FirstLight.exe")).wrap_err("Couldn't read game EXE")?)
		);

		let Some(platform) = GAME_HASHES.get(&*hash) else {
			intentional_halt!(format!(
				"Unrecognised game version. This version of SMF is designed for version {FL_VERSION} of 007 First \
				 Light. If the game has recently updated, the framework will need to be patched by its developers. If \
				 you're using a pirated or cracked version of the game, that's the problem."
			));
		};

		Some(Game {
			version: platform.version,
			platform: platform.platform,
			hash,
			path
		})
	} else if path.join("HITMAN2.exe").exists() {
		Some(Game {
			version: GlacierGame::H2,
			platform: if path.join("steam_api64.dll").exists() {
				Platform::Steam
			} else {
				Platform::Epic
			},
			hash: format!(
				"{:x}",
				md5::compute(fs::read(path.join("HITMAN2.exe")).wrap_err("Couldn't read game EXE")?)
			),
			path
		})
	} else if path.join("HITMAN.exe").exists() {
		Some(Game {
			version: GlacierGame::H1,
			platform: if path.join("steam_api64.dll").exists() {
				Platform::Steam
			} else if path.join("EOSSDK-Win64-Shipping.dll").exists() {
				Platform::Epic
			} else if path.join("..").join("MicrosoftGame.Config").exists() {
				Platform::Microsoft
			} else {
				Platform::GOG
			},
			hash: format!(
				"{:x}",
				md5::compute(if path.join("..").join("MicrosoftGame.Config").exists() {
					fs::read(path.join("..").join("MicrosoftGame.Config")).wrap_err("Couldn't read game config")?
				} else {
					fs::read(path.join("HITMAN.exe")).wrap_err("Couldn't read game EXE")?
				})
			),
			path
		})
	} else {
		None
	}
}

#[try_fn]
#[wrap_err("Couldn't load game files")]
#[instrument(skip_all)]
pub fn load_game_files(
	world: &impl Diagnostics,
	game_path: impl AsRef<Path>,
	game_version: GlacierGame,
	clear_mods: bool
) -> Result<(PathBuf, String, PartitionManager, Vec<LanguageCode>)> {
	let game_path = game_path.as_ref();

	let xtea_config = if game_version == GlacierGame::FL {
		XteaConfig::KNT
	} else {
		XteaConfig::Woa
	};

	let xtea = Xtea::new(xtea_config);

	let thumbs =
		IniFileSystem::from_path(game_path.join("thumbs.dat"), xtea_config).wrap_err("Couldn't load thumbs.dat")?;

	let (Ok(proj_path), Ok(relative_runtime_path), Ok(languages)) = (
		thumbs.option(("application", "PROJECT_PATH")),
		thumbs.option(("application", "RUNTIME_PATH")),
		thumbs.option(("application", "AvailableTextLocales"))
	) else {
		bail!("thumbs.dat was missing required properties");
	};

	// Workaround for the Linux filesystem's case sensitivity. Copied from GlacierKit (credit: Dafitius)
	let relative_runtime_path_uppercased = relative_runtime_path
		.char_indices()
		.map(|(idx, ch)| if idx == 0 { ch.to_ascii_uppercase() } else { ch })
		.collect::<String>();

	let runtime_folder = [relative_runtime_path, relative_runtime_path_uppercased]
		.iter()
		.flat_map(|folder| game_path.join(proj_path.replace('\\', "/")).join(folder).canonicalize())
		.find(|joined_path| joined_path.exists())
		.ok_or_eyre("Couldn't find valid runtime folder")?;

	let package_definition = if game_version == GlacierGame::H3 {
		CLEAN_PACKAGE_DEFINITION.to_owned()
	} else {
		let existing_pdef = fs::read(runtime_folder.join("packagedefinition.txt"))
			.wrap_err("Couldn't read packagedefinition.txt file")?;

		let existing_pdef = if xtea.is_encrypted_text_file(&existing_pdef) {
			xtea.decrypt_text_file(&existing_pdef)
				.map_err(|x| eyre!("XTEA decryption error for thumbs: {:?}", x))?
		} else {
			String::from_utf8(existing_pdef)?
		};

		if regex_captures_iter!(r"patchlevel=(\d+)", &existing_pdef).any(|x| x[1].parse::<usize>().is_ok_and(|x| x > 9))
			|| existing_pdef.contains("smfpart")
			|| existing_pdef.contains("Patched by Simple Mod Framework.")
		{
			if !runtime_folder.join("packagedefinition.txt.clean").exists() {
				intentional_halt!(
					"Your packagedefinition.txt is modded and no clean copy can be found! Verify your game files and \
					 try again."
				);
			}

			fs::read_to_string(runtime_folder.join("packagedefinition.txt.clean"))
				.wrap_err("Couldn't read packagedefinition.txt.clean file")?
		} else {
			if clear_mods {
				fs::write(runtime_folder.join("packagedefinition.txt.clean"), &existing_pdef)?;
			}

			existing_pdef
		}
	};

	let mut partitions = match game_version {
		GlacierGame::H1 => H2016Parser::parse(package_definition.as_bytes()),
		GlacierGame::H2 => HM2Parser::parse(package_definition.as_bytes()),
		GlacierGame::H3 => HM3Parser::parse(package_definition.as_bytes()),
		GlacierGame::FL => BondParser::parse(package_definition.as_bytes())
	}
	.wrap_err("Couldn't read packagedefinition")?;

	let partition_names = partitions
		.iter()
		.filter_map(|x| x.name.as_ref().map(|name| (x.id.index, name.to_owned())))
		.collect::<HashMap<_, _>>();

	// Give names to unnamed partitions
	for partition in &mut partitions {
		if partition.name.is_none() {
			match &partition.id.part_type {
				PartitionType::LanguageStandard(lang) | PartitionType::LanguageDlc(lang) => {
					partition.name = Some(format!(
						"{}_{}",
						partition_names
							.get(&partition.id.index)
							.ok_or_eyre("Language package had no associated regular package")?,
						lang
					));
				}

				_ => {
					partition.name = Some(format!("partition{}", partition.id.index));
				}
			}
		}
	}

	// Check for duplicate partition names
	if partitions.iter().map(|x| x.name.as_ref().unwrap()).unique().count() != partitions.len() {
		intentional_halt!(
			"Duplicate partition names found in packagedefinition.txt. Verify your game files and try again."
		);
	}

	for rpkg in fs::read_dir(&runtime_folder).wrap_err("Couldn't read runtime folder")? {
		let rpkg = rpkg?;
		if let Some((_, patch)) = regex_captures!(r"patch([0-9]+)\.rpkg$", &rpkg.file_name().to_string_lossy()) {
			let patch = patch.parse::<usize>()?;

			if let Some(partition) = partitions
				.iter()
				.find(|x| x.filename(PatchId::Patch(patch)) == rpkg.file_name().to_string_lossy())
			{
				if patch > partition.patch_level {
					if clear_mods {
						if let Err(e) = fs::OpenOptions::new().read(true).write(true).open(rpkg.path()) {
							intentional_halt!(format!(
								"Couldn't access {}. Make sure the game is fully closed before applying mods. The \
								 error: {}",
								rpkg.path().trim_prefix(&runtime_folder).display(),
								e
							));
						}

						fs::remove_file(rpkg.path())?;
					} else if !(patch == 100 || (game_version == GlacierGame::H1 && patch == partition.patch_level + 1))
					{
						world.emit_diagnostic(Diagnostic {
							kind: DiagnosticKind::UnrecognizedPatch {
								file_name: rpkg.file_name().to_string_lossy().to_string()
							},
							target: DiagnosticTarget::None
						})?;
					}
				}
			} else if clear_mods {
				if let Err(e) = fs::OpenOptions::new().read(true).write(true).open(rpkg.path()) {
					intentional_halt!(format!(
						"Couldn't access {}. Make sure the game is fully closed before applying mods. The error: {}",
						rpkg.path().trim_prefix(&runtime_folder).display(),
						e
					));
				}

				fs::remove_file(rpkg.path())?;
			}
		} else if regex_is_match!(r"^(chunk|dlc)([0-9]+)\.rpkg$", &rpkg.file_name().to_string_lossy())
			&& !partitions
				.iter()
				.any(|p| p.filename(PatchId::Base) == rpkg.file_name().to_string_lossy())
			&& clear_mods
		{
			if let Err(e) = fs::OpenOptions::new().read(true).write(true).open(rpkg.path()) {
				intentional_halt!(format!(
					"Couldn't access {}. Make sure the game is fully closed before applying mods. The error: {}",
					rpkg.path().trim_prefix(&runtime_folder).display(),
					e
				));
			}

			fs::remove_file(rpkg.path())?;
		}
	}

	if game_path.join("mods").exists() {
		for file in fs::read_dir(game_path.join("mods"))
			.wrap_err("Couldn't read SDK mods folder")?
			.filter_map(|entry| entry.ok())
		{
			if file.file_type()?.is_symlink() && clear_mods {
				fs::remove_file(file.path()).wrap_err("Couldn't remove symlink from SDK mods folder")?;
			}
		}
	}

	let mut partition_manager = PartitionManager::new(
		runtime_folder.to_owned(),
		game_version.into(),
		&PackageDefinitionSource::Custom(partitions)
	)
	.wrap_err("Couldn't create partition manager")?;

	partition_manager
		.mount_partitions_par(|_, _| {})
		.wrap_err("Couldn't mount partitions")?;

	// First Light: Read languages INIF resources
	let mut used_languages_inif = false;
	let language_map = match game_version {
		GlacierGame::FL => {
			used_languages_inif = true;

			let rrid: RuntimeResourceID = rid!("[assembly:/_glacier/ini/languages.ini].ini")
				.as_u64_for(GamePlatform::PC)
				.into();
			let partition = partition_manager
				.partitions_with_resource(&rrid)
				.into_iter()
				.next()
				.ok_or_eyre("Couldn't find languages.ini")?;
			let data = partition_manager
				.read_resource_from(partition, rrid)
				.wrap_err("Couldn't read languages.ini")?;

			let ini = IniFile::from_content("languages.ini", &String::from_utf8(data)?)
				.wrap_err("Couldn't parse languages.ini")?;

			ini.get_option("Languages", "Languages")
				.wrap_err("languages.ini has no Languages option")?
		}
		_ => languages
	};

	let mut languages: Vec<LanguageCode> = language_map
		.split(',')
		.map(|l| l.trim().try_into())
		.collect::<Result<_, _>>()
		.wrap_err("Invalid language code in the game's language list")?;

	// thumbs.dat can exclude the `xx` langauge, which is always first.
	// languages.ini already contains the full list, so it can be used as-is.
	if !used_languages_inif && !languages.iter().any(|l| *l == "xx") {
		languages.insert(0, "xx".try_into()?);
	}

	(runtime_folder, package_definition, partition_manager, languages)
}

#[derive(Debug, Clone)]
pub struct GameOutput {
	is_custom: bool,
	retail_path: PathBuf,
	dx12_retail_path: Option<PathBuf>,
	runtime_path: PathBuf,
	version: GlacierGame
}

impl GameOutput {
	pub fn from_game(game: &GameContext) -> Self {
		Self {
			is_custom: false,
			retail_path: game.retail_path.to_owned(),
			dx12_retail_path: {
				let path = game.retail_path.parent().unwrap().join("dx12Retail");
				path.exists().then_some(path)
			},
			runtime_path: game.runtime_path.to_owned(),
			version: game.version
		}
	}

	pub fn from_custom(game: &GameContext, output_folder: impl AsRef<Path>) -> Self {
		let output_folder = output_folder.as_ref();

		{
			let _span = tracing::info_span!("Clearing custom output directory").entered();
			let _ = fs::remove_dir_all(output_folder);
		}

		Self {
			is_custom: true,
			retail_path: output_folder.join("Retail"),
			dx12_retail_path: game
				.retail_path
				.parent()
				.unwrap()
				.join("dx12Retail")
				.exists()
				.then_some(output_folder.join("dx12Retail")),
			runtime_path: output_folder.join("Runtime"),
			version: game.version
		}
	}
}

impl Output for GameOutput {
	#[try_fn]
	fn emit_sdk_mod(&self, name: String, path: PathBuf) -> Result<()> {
		if !self.is_custom
			&& (!(self.retail_path.join("ZHMModSDK.dll").exists() || self.retail_path.join("ZKntSdk.dll").exists())
				|| !self.retail_path.join("dinput8.dll").exists())
		{
			intentional_halt!(
				"Deploying SDK mods requires the appropriate SDK to be installed. The Mod Manager can do this for \
				 you; check the Settings page."
			);
		}

		fs::create_dir_all(self.retail_path.join("mods"))?;

		let sdk_dll = self.retail_path.join("mods").join(name);

		#[cfg(windows)]
		{
			std::os::windows::fs::symlink_file(&path, sdk_dll)
				.wrap_err("Couldn't create symlink in SDK mods folder")?;
		}
		#[cfg(unix)]
		{
			std::os::unix::fs::symlink(&path, sdk_dll).wrap_err("Couldn't create symlink in SDK mods folder")?;
		}
	}

	#[try_fn]
	fn emit_package_definition(&self, package_definition: String) -> Result<()> {
		fs::create_dir_all(&self.runtime_path)?;
		fs::write(
			self.runtime_path.join("packagedefinition.txt"),
			Xtea::new(if self.version == GlacierGame::FL {
				XteaConfig::KNT
			} else {
				XteaConfig::Woa
			})
			.encrypt_text_file(package_definition.to_owned())
			.map_err(|x| eyre!("XTEA encryption error: {:?}", x))?
		)?;
	}

	#[try_fn]
	fn emit_thumbs(&self, thumbs: String) -> Result<()> {
		if let Some(dx12_retail_path) = &self.dx12_retail_path {
			fs::create_dir_all(dx12_retail_path)?;
			fs::write(
				dx12_retail_path.join("thumbs.dat"),
				Xtea::new(if self.version == GlacierGame::FL {
					XteaConfig::KNT
				} else {
					XteaConfig::Woa
				})
				.encrypt_text_file(thumbs.to_owned())
				.map_err(|x| eyre!("XTEA encryption error: {:?}", x))?
			)?;
		}

		fs::create_dir_all(&self.retail_path)?;
		fs::write(
			self.retail_path.join("thumbs.dat"),
			Xtea::new(if self.version == GlacierGame::FL {
				XteaConfig::KNT
			} else {
				XteaConfig::Woa
			})
			.encrypt_text_file(thumbs.to_owned())
			.map_err(|x| eyre!("XTEA encryption error: {:?}", x))?
		)?;
	}

	#[try_fn]
	fn emit_rpkg(&self, package: (PartitionId, PatchId), contents: &[u8]) -> Result<()> {
		fs::create_dir_all(&self.runtime_path)?;
		fs::write(self.runtime_path.join(package.0.to_filename(package.1)), contents)?;
	}
}

#[derive(Debug, Clone)]
pub struct Filesystem {
	mods_folder: PathBuf,
	mods: Vec<ModID>,
	manifests: PapayaMap<ModID, Arc<Manifest>>
}

impl Filesystem {
	#[try_fn]
	pub fn new(mods_folder: impl AsRef<Path>) -> Result<Self> {
		let mods_folder = mods_folder.as_ref().to_owned();

		let mods: Vec<ModID> = fs::read_dir(&mods_folder)?
			.collect::<Result<Vec<_>, _>>()?
			.into_iter()
			.filter(|x| {
				![
					"DO NOT TOUCH THIS FOLDER",
					"USE THE ADD A MOD BUTTON TO ADD MODS",
					"desktop.ini"
				]
				.iter()
				.any(|y| x.file_name().to_string_lossy() == *y)
			})
			.sorted_by_key(|x| x.file_name())
			.map(|x| {
				if !x.path().is_dir() {
					intentional_halt!(
						"There are unrecognised files in your Mods folder. You should ALWAYS use the Add a Mod button \
						 to add mods - it's easy to break the framework by tampering with the Mods folder."
					);
				}

				match ModID::try_from(EcoString::from(x.file_name().to_string_lossy())) {
					Ok(id) => Ok(id),
					Err(e) => {
						intentional_halt!(
							"There are unrecognised files in your Mods folder. You should ALWAYS use the Add a Mod \
							 button to add mods - it's easy to break the framework by tampering with the Mods folder."
						);
					}
				}
			})
			.collect::<Result<_>>()?;

		Self {
			mods,
			mods_folder,
			manifests: Default::default()
		}
	}

	pub fn mods_folder(&self) -> &PathBuf {
		&self.mods_folder
	}
}

impl Mods for Filesystem {
	#[try_fn]
	#[wrap_err("Couldn't get mods")]
	fn get_all_mods(&self) -> Result<Vec<ModID>> {
		self.mods.to_owned()
	}

	fn get_mod_root(&self, id: &ModID) -> Option<PathBuf> {
		Some(self.mods_folder.join(id.as_str()))
	}

	#[try_fn]
	#[wrap_err("Couldn't get manifest for {}", id.as_str())]
	fn get_mod_manifest(&self, id: &ModID) -> Result<Arc<Manifest>> {
		let manifests = self.manifests.pin();

		if let Some(cached) = manifests.get(id) {
			cached.clone()
		} else {
			let manifest_path = self.mods_folder.join(id.as_str()).join("manifest.json");

			let manifest = serde_path_to_error::deserialize::<_, Manifest>(&mut Deserializer::from_slice(
				&fs::read(manifest_path)
					.wrap_err_with(|| format!("Couldn't read manifest file for {}", id.as_str()))?
			))
			.wrap_err_with(|| format!("Couldn't parse manifest file for {}", id.as_str()))
			.intentional()?;

			if manifest.id != *id {
				return Err(eyre!(
					"Mismatched mod ID between folder name ({}) and manifest ({})",
					id,
					manifest.id
				))
				.intentional();
			}

			let manifest = Arc::new(manifest);
			manifests.insert(id.to_owned(), manifest.clone());
			manifest
		}
	}

	#[try_fn]
	#[wrap_err("Couldn't read file {} in mod {}", path.as_str(), id.as_str())]
	fn read_mod_file(&self, id: &ModID, path: &RelativePath) -> Result<Vec<u8>> {
		let mod_path = self.get_mod_root(id).unwrap();
		fs::read(path.to_logical_path(mod_path))?
	}

	#[try_fn]
	#[wrap_err("Couldn't read content folder {} in mod {}", content_folder.as_str(), id.as_str())]
	#[instrument(skip_all)]
	fn read_mod_content_folder(&self, id: &ModID, content_folder: &RelativePath) -> Result<Vec<RelativePathBuf>> {
		let mod_path = self.get_mod_root(id).unwrap();

		WalkDir::new(content_folder.to_logical_path(&mod_path))
			.sort_by_file_name()
			.into_iter()
			.map(|entry| {
				let entry = entry?;
				if entry.file_type().is_file() && entry.path().extension().is_some() {
					Ok(Some(entry.path().relative_to(&mod_path)?))
				} else {
					Ok(None)
				}
			})
			.flatten_ok()
			.collect::<Result<Vec<_>>>()?
	}

	#[try_fn]
	#[wrap_err("Couldn't read blob folder {} in mod {}", blob_folder.as_str(), id.as_str())]
	#[instrument(skip_all)]
	fn read_mod_blob_folder(&self, id: &ModID, blob_folder: &RelativePath) -> Result<Vec<(String, RelativePathBuf)>> {
		let mod_path = self.get_mod_root(id).unwrap();
		let blob_folder = blob_folder.to_logical_path(&mod_path);

		WalkDir::new(&blob_folder)
			.sort_by_file_name()
			.into_iter()
			.map(|entry| {
				let entry = entry.wrap_err("Error reading blob folder")?;

				if entry.file_type().is_file() && !entry.file_name().to_string_lossy().ends_with(".ini") {
					Ok(Some((
						entry.path().relative_to(&blob_folder)?.to_string().to_lowercase(),
						entry.path().relative_to(&mod_path)?
					)))
				} else {
					Ok(None)
				}
			})
			.collect::<Result<Vec<_>>>()?
			.into_iter()
			.flatten()
			.collect()
	}
}

impl ModsWritable for Filesystem {
	#[try_fn]
	#[wrap_err("Couldn't write manifest for {}", id.as_str())]
	fn write_mod_manifest(&self, id: &ModID, manifest: Manifest) -> Result<()> {
		if manifest.id != *id {
			bail!("Tried to write manifest with ID {} to mod {}", manifest.id, id);
		}

		let mod_path = self.get_mod_root(id).unwrap();
		fs::write(
			mod_path.join("manifest.json"),
			format_json(&serde_json::to_string(&manifest)?)?
		)?;

		self.manifests.pin().insert(id.to_owned(), manifest.into());
	}

	#[try_fn]
	#[wrap_err("Couldn't write to file {} in mod {}", path.as_str(), id.as_str())]
	fn write_mod_file(&self, id: &ModID, path: &RelativePath, contents: &[u8]) -> Result<()> {
		let mod_path = self.get_mod_root(id).unwrap();
		fs::write(path.to_logical_path(mod_path), contents)?;
	}

	#[try_fn]
	#[wrap_err("Couldn't remove file {} in mod {}", path.as_str(), id.as_str())]
	fn remove_mod_file(&self, id: &ModID, path: &RelativePath) -> Result<()> {
		let mod_path = self.get_mod_root(id).unwrap();
		fs::remove_file(path.to_logical_path(mod_path))?;
	}
}
