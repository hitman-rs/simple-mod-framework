use std::{
	fs,
	io::Cursor,
	path::{Path, PathBuf}
};

use clap::{Parser, ValueEnum};
use color_eyre::eyre::{OptionExt, Result, WrapErr, bail, eyre};
use glacier_commons::{hash_list::HASH_LIST, metadata::ResourceMetadata};
use rpkg_rs::resource::resource_package::ResourcePackage;
use serde::{Deserialize, Serialize};
use simple_mod_framework::{APP_VERSION, world::LogDiagnostics};
use simple_mod_framework_core::game::{GameContext, detect_game};
use simple_mod_framework_types::{Config, Manifest};
use tonytools::sweet::hashlist::SweetHashList;
use walkdir::WalkDir;

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TestConfig {
	pub id: String,
	pub compare_to_expected: Option<PathBuf>,
	pub mods: Vec<ModConfig>,
	pub config: Config
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModConfig {
	pub url: String,

	#[serde(default)]
	pub needs_upgrade: bool
}

#[derive(Parser)]
struct Args {
	task: Task,
	configs: Vec<PathBuf>
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Task {
	Prepare,
	Deploy
}

#[tokio::main]
async fn main() -> Result<()> {
	let args = Args::parse();

	let configs: Vec<TestConfig> = args
		.configs
		.into_iter()
		.map(|path| Ok(serde_json::from_slice(&fs::read(path)?)?))
		.collect::<Result<_>>()?;

	std::env::set_current_dir(std::env::current_exe()?.parent().ok_or_eyre("No parent dir")?)?;

	let progress = if args.task == Task::Deploy {
		Some(simple_mod_framework::run::init_globals()?.1)
	} else {
		None
	};

	log::info!("Updating hash lists");
	HASH_LIST.load_latest().await?;
	let sweethl_data =
		reqwest::get("https://github.com/glacier-modding/Game-l10n-Hashes/releases/latest/download/hash_list.g2sw")
			.await?
			.error_for_status()?
			.bytes()
			.await?;
	let sweethl = SweetHashList::load(&sweethl_data)?;
	fs::write("sweet_hash_list.g2sw", sweethl_data)?;

	log::info!("Acquiring v2 mods info");
	let v2_mods_info = reqwest::get("https://hitman-resources.atampy25.workers.dev/smf-api/v2-mods")
		.await?
		.json()
		.await?;

	for config in configs {
		let mods_folder = Path::new("Mods");
		let _ = fs::remove_dir_all(mods_folder);
		fs::create_dir_all(mods_folder)?;

		let game = if let Some(game_path) = &config.config.game_path {
			log::info!("Loading game files from {}", game_path.display());
			Some(GameContext::from_game(
				detect_game(game_path)
					.wrap_err("Couldn't detect game")?
					.ok_or_eyre("No game detected")?,
				&LogDiagnostics,
				false
			)?)
		} else {
			None
		};

		for mod_config in &config.mods {
			log::info!("Acquiring mod from {}", mod_config.url);
			let mod_archive = reqwest::get(&mod_config.url).await?.error_for_status()?.bytes().await?;

			if mod_config.needs_upgrade {
				log::info!("Extracting mod");
				let Some(mod_folder) = compress_tools::list_archive_files(Cursor::new(&mod_archive))?
					.into_iter()
					.find(|f| !f.trim_end_matches('/').contains('/'))
					.map(|f| mods_folder.join(f.trim_end_matches('/')))
				else {
					bail!("Mod archive does not contain a top-level folder");
				};

				compress_tools::uncompress_archive(
					Cursor::new(&mod_archive),
					mods_folder,
					compress_tools::Ownership::Ignore
				)?;

				let Some(game) = &game else {
					bail!("Game path is required for mod upgrade");
				};

				log::info!("Upgrading mod");
				simple_mod_framework_upgrade::upgrade_mod(
					game,
					&sweethl,
					&v2_mods_info,
					&mod_folder,
					APP_VERSION.to_owned(),
					|progress| {
						log::debug!("{progress}");
					}
				)?;

				fs::rename(
					&mod_folder,
					mods_folder.join(
						serde_json::from_slice::<Manifest>(&fs::read(mod_folder.join("manifest.json"))?)?
							.id
							.as_str()
					)
				)?;
			} else {
				let archive_contents = compress_tools::list_archive_files(Cursor::new(&mod_archive))?;

				if archive_contents.iter().any(|f| f == "manifest.json") {
					// Regular v3 mod
					log::info!("Extracting manifest");
					let mut manifest = vec![];
					compress_tools::uncompress_archive_file(Cursor::new(&mod_archive), &mut manifest, "manifest.json")?;
					let manifest = serde_json::from_slice::<Manifest>(&manifest)?;

					log::info!("Extracting mod");
					compress_tools::uncompress_archive(
						Cursor::new(&mod_archive),
						&mods_folder.join(manifest.id.as_str()),
						compress_tools::Ownership::Ignore
					)?;
				} else {
					// Assume we need to extract a subfolder (e.g. GitHub ZIP download)
					log::info!("Extracting mod");
					let Some(mod_folder) = archive_contents
						.into_iter()
						.find(|f| !f.trim_end_matches('/').contains('/'))
						.map(|f| mods_folder.join(f.trim_end_matches('/')))
					else {
						bail!("Mod archive does not contain a top-level folder");
					};

					compress_tools::uncompress_archive(
						Cursor::new(&mod_archive),
						mods_folder,
						compress_tools::Ownership::Ignore
					)?;

					fs::rename(
						&mod_folder,
						mods_folder.join(
							serde_json::from_slice::<Manifest>(&fs::read(mod_folder.join("manifest.json"))?)?
								.id
								.as_str()
						)
					)?;
				}
			}
		}

		fs::write("config.json", serde_json::to_vec(&config.config)?)?;

		if args.task == Task::Deploy
			&& let Some(progress) = &progress
			&& let Some(game) = &game
		{
			simple_mod_framework::run::deploy(progress.clone())
				.await
				.wrap_err("Deploy failure")?;

			if let Some(expected_path) = &config.compare_to_expected {
				let Some(output_path) = &config.config.use_alternative_output_directory else {
					bail!("Must set useAlternativeOutputDirectory for comparison");
				};

				let output_files = WalkDir::new(output_path)
					.sort_by_file_name()
					.into_iter()
					.filter_map(|entry| entry.ok())
					.filter(|entry| entry.file_type().is_file())
					.map(|entry| entry.path().strip_prefix(output_path).unwrap().to_owned())
					.collect::<Vec<_>>();

				if expected_path.exists()
					&& let Ok(expected_hash) = fs::read_to_string(expected_path.join("hash.txt"))
					&& expected_hash == game.hash
					&& let Ok(expected_config) = fs::read(expected_path.join("config.json"))
					&& let Ok(expected_config) = serde_json::from_slice::<TestConfig>(&expected_config)
					&& expected_config == config
				{
					log::info!("Comparing against expected output at {}", expected_path.display());

					let expected_path = expected_path.join("output");

					let expected_files = WalkDir::new(&expected_path)
						.sort_by_file_name()
						.into_iter()
						.filter_map(|entry| entry.ok())
						.filter(|entry| entry.file_type().is_file())
						.map(|entry| entry.path().strip_prefix(&expected_path).unwrap().to_owned())
						.collect::<Vec<_>>();

					assert_eq!(output_files, expected_files);

					for file in expected_files {
						let expected_file = expected_path.join(&file);
						let output_file = output_path.join(&file);

						if file.extension().and_then(|x| x.to_str()).is_some_and(|x| x == "rpkg") {
							let expected = ResourcePackage::from_file(&expected_file, game.version.into())?;
							let output = ResourcePackage::from_file(&output_file, game.version.into())?;

							if expected.unneeded_resource_ids() != output.unneeded_resource_ids() {
								fs::copy(output_file, "observed_output")?;
								fs::copy(expected_file, "expected_output")?;
								bail!("File {} contains different unneeded resources", file.display());
							}

							if expected.resources().keys().collect::<Vec<_>>()
								!= output.resources().keys().collect::<Vec<_>>()
							{
								fs::copy(output_file, "observed_output")?;
								fs::copy(expected_file, "expected_output")?;
								bail!("File {} contains different resources", file.display());
							}

							for id in expected.resources().keys() {
								let expected_meta =
									ResourceMetadata::from_rpkg_rs(&expected.resources()[id], &game.languages)?;

								let output_meta =
									ResourceMetadata::from_rpkg_rs(&output.resources()[id], &game.languages)?;

								if expected_meta != output_meta {
									fs::copy(output_file, "observed_output")?;
									fs::copy(expected_file, "expected_output")?;
									bail!(
										"File {} contains different metadata for resource {}",
										file.display(),
										id
									);
								}

								if let rpkg_diff::ResourceDiff::Different { description } = rpkg_diff::diff(
									&expected_meta,
									&expected.read_resource(id)?,
									&output_meta,
									&output.read_resource(id)?
								)
								.map_err(|e| eyre!(e))?
								{
									fs::copy(output_file, "observed_output")?;
									fs::copy(expected_file, "expected_output")?;
									bail!(
										"File {} has difference in resource {}{}",
										file.display(),
										id,
										description.map(|d| format!(": {d}")).unwrap_or_default()
									);
								}
							}
						} else {
							let expected_data = fs::read(&expected_file)?;
							let output_data = fs::read(&output_file)?;
							if output_data != expected_data {
								fs::write("observed_output", &output_data)?;
								fs::write("expected_output", &expected_data)?;
								bail!("File {} does not match", file.display());
							}
						}
					}
				} else {
					log::info!("Saving new expected output to {}", expected_path.display());

					let _ = fs::remove_dir_all(expected_path);
					fs::create_dir_all(expected_path.join("output"))?;
					fs::write(expected_path.join("config.json"), serde_json::to_vec(&config)?)?;

					fs::write(expected_path.join("hash.txt"), &game.hash)?;

					for file in output_files {
						let output_file = output_path.join(&file);
						let expected_file = expected_path.join("output").join(&file);
						if let Some(parent) = expected_file.parent() {
							fs::create_dir_all(parent)?;
						}
						fs::copy(output_file, expected_file)?;
					}
				}
			}
		}
	}

	Ok(())
}
