use std::fmt::{Display, Formatter};

use glacier_commons::metadata::{ReferenceType, RuntimeID};
use relative_path::RelativePathBuf;
use serde::{Deserialize, Serialize};
use simple_mod_framework_types::{ModID, VersionPlatform};
use specta::Type;

#[derive(Serialize, Deserialize, Debug, Clone, Type)]
#[serde(tag = "type", content = "data", rename_all = "camelCase")]
pub enum DiagnosticSeverity {
	Low,
	Medium,
	High
}

#[derive(Serialize, Deserialize, Debug, Clone, Type)]
#[serde(tag = "type", content = "data", rename_all = "camelCase")]
pub enum DiagnosticTarget {
	None,
	Mod {
		#[serde(rename = "modId")]
		mod_id: ModID
	},
	Operation {
		/// The source of this node; the mod's ID.
		#[serde(rename = "modId")]
		mod_id: ModID,

		/// The file which produced this node, relative to the mod root.
		#[specta(type = String)]
		source: RelativePathBuf,

		/// If this node was produced by a script, a unique identifier for the operation distinguishing it from others from the same script.
		#[serde(rename = "scriptIdentifier")]
		script_identifier: Option<String>
	}
}

#[derive(Serialize, Deserialize, Debug, Clone, Type)]
pub struct Diagnostic {
	pub kind: DiagnosticKind,
	pub target: DiagnosticTarget
}

#[derive(Serialize, Deserialize, Debug, Clone, Type)]
#[serde(tag = "type", content = "data", rename_all = "camelCase")]
pub enum DiagnosticKind {
	ModdedResourceAlreadyIdentical {
		resource: RuntimeID
	},
	VanillaResourceAlreadyIdentical {
		resource: RuntimeID
	},
	UnsupportedPlatform {
		platform: VersionPlatform,
		supported: Vec<VersionPlatform>
	},
	ApplyingMigration {
		message: String
	},
	UnrecognizedPatch {
		file_name: String
	},
	QuickEntityPatchDiagnostic {
		diagnostic: String
	},
	QuickEntityPatchNoEffect,
	DestinationsItemNotFoundBefore {
		identifier: String
	},
	DestinationsItemNotFoundAfter {
		identifier: String
	},
	LocalisationOverrideSameValue {
		lang: String,
		key: String
	},
	ScriptDebug {
		message: String
	},
	ReferencedResourceNonexistent {
		resource: RuntimeID,
		reference_type: ReferenceType
	},
	ReferencedResourceDeleted {
		resource: RuntimeID,
		reference_type: ReferenceType
	},
	PackageDefinitionPlatformPath {
		suffix: String
	},
	UnusedResource {
		resource: RuntimeID
	},
	InvalidRestoreResource {
		resource: RuntimeID
	},
	UnusedRestoreResource {
		resource: RuntimeID
	}
}

impl DiagnosticKind {
	pub fn severity(&self) -> DiagnosticSeverity {
		match self {
			Self::UnsupportedPlatform { .. } => DiagnosticSeverity::Low,
			Self::ApplyingMigration { .. } => DiagnosticSeverity::Low,
			Self::UnusedResource { .. } => DiagnosticSeverity::Low,

			Self::ModdedResourceAlreadyIdentical { .. } => DiagnosticSeverity::Medium,
			Self::VanillaResourceAlreadyIdentical { .. } => DiagnosticSeverity::Medium,
			Self::UnrecognizedPatch { .. } => DiagnosticSeverity::Medium,
			Self::QuickEntityPatchDiagnostic { .. } => DiagnosticSeverity::Medium,
			Self::QuickEntityPatchNoEffect => DiagnosticSeverity::Medium,
			Self::DestinationsItemNotFoundBefore { .. } => DiagnosticSeverity::Medium,
			Self::DestinationsItemNotFoundAfter { .. } => DiagnosticSeverity::Medium,
			Self::LocalisationOverrideSameValue { .. } => DiagnosticSeverity::Medium,
			Self::InvalidRestoreResource { .. } => DiagnosticSeverity::Medium,
			Self::UnusedRestoreResource { .. } => DiagnosticSeverity::Medium,

			Self::ReferencedResourceNonexistent { reference_type, .. } => {
				if *reference_type == ReferenceType::Install {
					DiagnosticSeverity::High
				} else {
					DiagnosticSeverity::Medium
				}
			}

			Self::ReferencedResourceDeleted { reference_type, .. } => {
				if *reference_type == ReferenceType::Install {
					DiagnosticSeverity::High
				} else {
					DiagnosticSeverity::Medium
				}
			}

			Self::ScriptDebug { .. } => DiagnosticSeverity::High,
			Self::PackageDefinitionPlatformPath { .. } => DiagnosticSeverity::High
		}
	}
}

impl Display for DiagnosticKind {
	fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::ModdedResourceAlreadyIdentical { resource } => {
				write!(
					f,
					"Resource {} is already identical; this operation has no effect.",
					resource
				)
			}

			Self::VanillaResourceAlreadyIdentical { resource } => {
				write!(
					f,
					"Resource {} is already identical in the vanilla game; this operation has no effect.",
					resource
				)
			}

			Self::UnsupportedPlatform { platform, supported } => {
				write!(
					f,
					"This mod may not have been designed for {}. If you experience issues, try playing on {}.",
					platform,
					if supported.len() == 1 {
						supported[0].to_string()
					} else {
						format!(
							"{} or {}",
							supported
								.iter()
								.take(supported.len() - 1)
								.map(|x| x.to_string())
								.collect::<Vec<_>>()
								.join(", "),
							supported.last().unwrap()
						)
					}
				)
			}

			Self::ApplyingMigration { message } => {
				write!(f, "{}", message)
			}

			Self::UnrecognizedPatch { file_name } => {
				write!(
					f,
					"There is an unrecognised patch in your Runtime folder: {}. This could cause issues in-game and \
					 with other mods; remove the RPKG mod and re-add it through SMF with the Add Mod button for the \
					 best experience.",
					file_name
				)
			}

			Self::QuickEntityPatchDiagnostic { diagnostic, .. } => {
				write!(f, "In patching entity: {diagnostic}")
			}

			Self::QuickEntityPatchNoEffect => {
				write!(f, "The entity is already identical; this patch has no effect.")
			}

			Self::DestinationsItemNotFoundBefore { identifier } => {
				write!(f, "Couldn't find destinations item {} to place before", identifier)
			}

			Self::DestinationsItemNotFoundAfter { identifier } => {
				write!(f, "Couldn't find destinations item {} to place after", identifier)
			}

			Self::LocalisationOverrideSameValue { lang, key } => {
				write!(f, "Overriding existing localisation for {lang} with same value: {key}")
			}

			Self::ScriptDebug { message, .. } => {
				write!(f, "dbg called with arguments: {message}")
			}

			Self::ReferencedResourceNonexistent {
				resource,
				reference_type
			} => {
				write!(
					f,
					"Referenced resource {} does not exist and will be unavailable at runtime. {}",
					resource,
					if *reference_type == ReferenceType::Install {
						"This will likely cause game crashes."
					} else {
						"This could cause instability."
					}
				)
			}

			Self::ReferencedResourceDeleted {
				resource,
				reference_type
			} => {
				write!(
					f,
					"Referenced resource {} is present only as a deleted resource and will be unavailable at runtime. \
					 {} If you wish to restore it as-is (though this may cause its own issues), you can use \
					 restoreResources.",
					resource,
					if *reference_type == ReferenceType::Install {
						"This will likely cause game crashes."
					} else {
						"This could cause instability."
					}
				)
			}

			Self::PackageDefinitionPlatformPath { suffix } => {
				write!(
					f,
					"The specified package definition path includes a platform suffix .pc_{suffix}, which is almost \
					 certainly wrong; consider changing it to just .{suffix}"
				)
			}

			Self::UnusedResource { resource } => {
				write!(
					f,
					"Resource {resource} is not reachable from any partition root and will not be packed into the \
					 game files. Unless other mods are dependent on it, consider removing it from the mod to reduce \
					 size and deployment time."
				)
			}

			Self::InvalidRestoreResource { resource } => {
				write!(
					f,
					"Resource {resource} listed in restoreResources is not a deleted resource and will be ignored."
				)
			}

			Self::UnusedRestoreResource { resource } => {
				write!(
					f,
					"Resource {resource} listed in restoreResources was not referenced by any other resource and will \
					 be ignored."
				)
			}
		}
	}
}
