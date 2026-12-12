use std::sync::LazyLock;

use color_eyre::Result;
use glacier_commons::game::GlacierGame;
use itertools::Itertools;
use simple_mod_framework_types::{HashMap, Platform, VersionPlatform};
use tryvial::try_fn;

pub mod diagnostics;
pub mod game;
pub mod rkyv_helpers;
pub mod utils;
pub mod world;

pub const H3_VERSION: &str = "3.300.1";

pub const FL_VERSION: &str = "1.4.0";

pub static GAME_HASHES: LazyLock<HashMap<&'static str, VersionPlatform>> = LazyLock::new(|| {
	velcro::map_iter! {
		"023b684ad9e0270bed4a0a82d685a4bc": VersionPlatform { version: GlacierGame::H3, platform: Platform::Epic }, // base game
		"feab6885268f174e57688f86f6fb9ac6": VersionPlatform { version: GlacierGame::H3, platform: Platform::Epic }, // ansel unlock
		"440c835b019ab026dbb0aee48aa9552a": VersionPlatform { version: GlacierGame::H3, platform: Platform::Steam }, // base game
		"fe1867aa38e373ef0592611416129c67": VersionPlatform { version: GlacierGame::H3, platform: Platform::Steam }, // ansel unlock

		// Gamepass/store protects the EXE from reading so we can't hash it, instead we hash the game config
		"52bce2e92012649190be408d51380492": VersionPlatform { version: GlacierGame::H3, platform: Platform::Microsoft },

		"73bbe1c0e60c4d03c9f5067ffd04059c": VersionPlatform { version: GlacierGame::FL, platform: Platform::Steam },
	}
	.collect()
});

pub static CLEAN_PACKAGE_DEFINITION: LazyLock<String> = LazyLock::new(|| {
	include_str!("../assets/h3-packagedefinition.txt")
		.lines()
		.map(|x| x.trim())
		.collect_vec()
		.join("\r\n")
});

#[try_fn]
pub fn rune_install(_: &mut rune::Module) -> Result<()> {}
