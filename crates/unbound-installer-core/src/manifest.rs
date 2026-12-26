use std::collections::{HashMap, HashSet};

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::error::{InstallerError, Result};
use crate::storage::{StoragePathSpec, validate_match_glob, validate_storage_path_spec};
use crate::vars::{TemplateScope, preview_default_dirs, validate_template};

pub const CURRENT_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallerManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub app: AppMetadata,
    #[serde(default)]
    pub install: InstallConfig,
    #[serde(default)]
    pub components: Vec<ComponentSpec>,
    #[serde(default)]
    pub storage_paths: Vec<StoragePathSpec>,
    #[serde(default)]
    pub shortcuts: Vec<ShortcutSpec>,
    #[serde(default)]
    pub path_entries: Vec<PathEntrySpec>,
    #[serde(default)]
    pub file_associations: Vec<FileAssociationSpec>,
    #[serde(default)]
    pub registry_entries: Vec<RegistryEntrySpec>,
    #[serde(default)]
    pub hooks: HooksSpec,
    #[serde(default)]
    pub theme: ThemeSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppMetadata {
    pub id: String,
    pub name: String,
    pub version: String,
    pub publisher: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub support_url: Option<String>,
    #[serde(default)]
    pub license_file: Option<String>,
    #[serde(default)]
    pub license_text: Option<String>,
    pub executable: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub version_probe_args: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopePolicy {
    #[default]
    PerUser,
    PerMachine,
    UserChoice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallScope {
    #[default]
    PerUser,
    PerMachine,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallConfig {
    #[serde(default)]
    pub scope: ScopePolicy,
    #[serde(default)]
    pub default_scope: InstallScope,
    #[serde(default = "default_dir_user")]
    pub default_dir_user: String,
    #[serde(default = "default_dir_machine")]
    pub default_dir_machine: String,
    #[serde(default = "default_true")]
    pub allow_dir_change: bool,
    #[serde(default = "default_true")]
    pub allow_scope_change: bool,
    #[serde(default)]
    pub min_disk_space_bytes: u64,
    #[serde(default = "default_true")]
    pub register_uninstaller: bool,
    #[serde(default)]
    pub running_processes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_pointer_file: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub install_dir_cleanup_globs: Vec<String>,
}

impl Default for InstallConfig {
    fn default() -> Self {
        Self {
            scope: ScopePolicy::PerUser,
            default_scope: InstallScope::PerUser,
            default_dir_user: default_dir_user(),
            default_dir_machine: default_dir_machine(),
            allow_dir_change: true,
            allow_scope_change: true,
            min_disk_space_bytes: 0,
            register_uninstaller: true,
            running_processes: Vec::new(),
            storage_pointer_file: None,
            install_dir_cleanup_globs: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default = "default_true")]
    pub default_selected: bool,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub payload_prefix: String,
    #[serde(default)]
    pub parent: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutLocation {
    Desktop,
    StartMenu,
    StartMenuProgramFolder,
}

impl ShortcutLocation {
    #[must_use]
    pub const fn is_desktop(self) -> bool {
        matches!(self, Self::Desktop)
    }

    #[must_use]
    pub const fn is_start_menu(self) -> bool {
        matches!(self, Self::StartMenu | Self::StartMenuProgramFolder)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutRequirement {
    None,
    OptionalOnly,
    Mixed,
    AllRequired,
}

impl ShortcutRequirement {
    #[must_use]
    pub const fn has_any(self) -> bool {
        !matches!(self, Self::None)
    }

    #[must_use]
    pub const fn is_locked_required(self) -> bool {
        matches!(self, Self::AllRequired)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutSpec {
    pub name: String,
    pub target: String,
    #[serde(default)]
    pub arguments: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub icon_index: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_user_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_wm_class: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub terminal: bool,
    pub location: ShortcutLocation,
    #[serde(default)]
    pub component: Option<String>,
    #[serde(default = "default_true")]
    pub default_enabled: bool,
    #[serde(default = "default_true")]
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathEntrySpec {
    pub relative_dir: String,
    #[serde(default)]
    pub component: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileAssociationSpec {
    pub extension: String,
    pub prog_id: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub command_args: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub component: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryHive {
    CurrentUser,
    LocalMachine,
    AutoScope,
}

impl RegistryHive {
    #[must_use]
    pub fn resolve(self, scope: InstallScope) -> Self {
        match self {
            Self::AutoScope => match scope {
                InstallScope::PerUser => Self::CurrentUser,
                InstallScope::PerMachine => Self::LocalMachine,
            },
            other => other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RegistryValue {
    String(String),
    ExpandString(String),
    Dword(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryEntrySpec {
    pub hive: RegistryHive,
    pub subkey: String,
    pub value_name: String,
    pub value: RegistryValue,
    #[serde(default)]
    pub component: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookCommand {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub ignore_failure: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HooksSpec {
    #[serde(default)]
    pub pre_install: Vec<HookCommand>,
    #[serde(default)]
    pub post_install: Vec<HookCommand>,
    #[serde(default)]
    pub pre_uninstall: Vec<HookCommand>,
    #[serde(default)]
    pub post_uninstall: Vec<HookCommand>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeSpec {
    #[serde(default)]
    pub mode: ThemePreference,
    #[serde(default)]
    pub accent_color: Option<String>,
    #[serde(default)]
    pub welcome_title: Option<String>,
    #[serde(default)]
    pub welcome_subtitle: Option<String>,
    #[serde(default = "default_true")]
    pub use_mica: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_png_base64: Option<String>,
}

impl Default for ThemeSpec {
    fn default() -> Self {
        Self {
            mode: ThemePreference::System,
            accent_color: None,
            welcome_title: None,
            welcome_subtitle: None,
            use_mica: true,
            icon_png_base64: None,
        }
    }
}

impl ThemeSpec {
    pub fn set_icon_png_bytes(&mut self, png_bytes: &[u8]) {
        self.icon_png_base64 = Some(encode_base64(png_bytes));
    }

    pub fn icon_png_bytes(&self) -> Result<Option<Vec<u8>>> {
        match &self.icon_png_base64 {
            Some(encoded) => decode_base64(encoded).map(Some),
            None => Ok(None),
        }
    }
}

impl InstallerManifest {
    pub fn from_toml_str(input: &str) -> Result<Self> {
        let manifest: Self =
            toml::from_str(input).map_err(|err| InstallerError::ManifestParse(err.to_string()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn to_toml_string(&self) -> Result<String> {
        toml::to_string_pretty(self).map_err(|err| InstallerError::ManifestParse(err.to_string()))
    }

    pub fn parsed_version(&self) -> Result<Version> {
        Version::parse(&self.app.version).map_err(|err| {
            InstallerError::ManifestValidation(format!(
                "invalid semver version '{}': {err}",
                self.app.version
            ))
        })
    }

    #[must_use]
    pub fn has_start_menu_shortcuts(&self) -> bool {
        self.shortcuts.iter().any(|s| s.location.is_start_menu())
    }

    #[must_use]
    pub fn has_desktop_shortcuts(&self) -> bool {
        self.shortcuts.iter().any(|s| s.location.is_desktop())
    }

    #[must_use]
    pub fn default_start_menu_shortcuts_enabled(&self) -> bool {
        self.shortcuts
            .iter()
            .any(|s| s.location.is_start_menu() && (s.default_enabled || !s.optional))
    }

    #[must_use]
    pub fn default_desktop_shortcuts_enabled(&self) -> bool {
        self.shortcuts
            .iter()
            .any(|s| s.location.is_desktop() && (s.default_enabled || !s.optional))
    }

    #[must_use]
    pub fn start_menu_shortcut_requirement(
        &self,
        selected_components: Option<&[String]>,
    ) -> ShortcutRequirement {
        self.shortcut_requirement_for(|loc| loc.is_start_menu(), selected_components)
    }

    #[must_use]
    pub fn desktop_shortcut_requirement(
        &self,
        selected_components: Option<&[String]>,
    ) -> ShortcutRequirement {
        self.shortcut_requirement_for(|loc| loc.is_desktop(), selected_components)
    }

    fn shortcut_requirement_for(
        &self,
        location_match: impl Fn(ShortcutLocation) -> bool,
        selected_components: Option<&[String]>,
    ) -> ShortcutRequirement {
        let mut has_required = false;
        let mut has_optional = false;
        for spec in &self.shortcuts {
            if !location_match(spec.location) {
                continue;
            }
            if let (Some(selected), Some(comp_id)) =
                (selected_components, spec.component.as_deref())
                && !selected.iter().any(|id| id == comp_id)
            {
                continue;
            }
            if spec.optional {
                has_optional = true;
            } else {
                has_required = true;
            }
        }
        match (has_required, has_optional) {
            (false, false) => ShortcutRequirement::None,
            (false, true) => ShortcutRequirement::OptionalOnly,
            (true, true) => ShortcutRequirement::Mixed,
            (true, false) => ShortcutRequirement::AllRequired,
        }
    }

    #[must_use]
    pub fn default_dir_for_scope(&self, scope: InstallScope) -> &str {
        match scope {
            InstallScope::PerUser => &self.install.default_dir_user,
            InstallScope::PerMachine => &self.install.default_dir_machine,
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema_version != CURRENT_SCHEMA_VERSION {
            return Err(InstallerError::ManifestValidation(format!(
                "unsupported schema_version {}, expected {CURRENT_SCHEMA_VERSION}",
                self.schema_version
            )));
        }

        validate_identifier(&self.app.id, "app.id")?;

        if self.app.name.trim().is_empty() {
            return Err(InstallerError::ManifestValidation(
                "app.name must not be empty".to_owned(),
            ));
        }
        if self.app.publisher.trim().is_empty() {
            return Err(InstallerError::ManifestValidation(
                "app.publisher must not be empty".to_owned(),
            ));
        }
        if self.app.executable.trim().is_empty() {
            return Err(InstallerError::ManifestValidation(
                "app.executable must not be empty".to_owned(),
            ));
        }
        let _ = self.parsed_version()?;

        match (self.install.scope, self.install.default_scope) {
            (ScopePolicy::PerUser, InstallScope::PerMachine) => {
                return Err(InstallerError::ManifestValidation(
                    "install.default_scope cannot be per_machine when install.scope is per_user"
                        .to_owned(),
                ));
            }
            (ScopePolicy::PerMachine, InstallScope::PerUser) => {
                return Err(InstallerError::ManifestValidation(
                    "install.default_scope cannot be per_user when install.scope is per_machine"
                        .to_owned(),
                ));
            }
            _ => {}
        }

        let _ = preview_default_dirs(self)?;

        if let Some(pointer_file) = &self.install.storage_pointer_file {
            if pointer_file.trim().is_empty() {
                return Err(InstallerError::ManifestValidation(
                    "install.storage_pointer_file must not be empty when specified".to_owned(),
                ));
            }
            validate_template(
                pointer_file,
                "install.storage_pointer_file",
                TemplateScope::PostInstall,
            )?;
        }

        for glob in &self.install.install_dir_cleanup_globs {
            validate_match_glob(glob)?;
        }

        for spec in &self.storage_paths {
            validate_storage_path_spec(spec)?;
            validate_template(&spec.path, "storage_paths.path", TemplateScope::PostInstall)?;
        }

        if self.components.is_empty() {
            return Err(InstallerError::ManifestValidation(
                "manifest must define at least one component".to_owned(),
            ));
        }

        let mut component_map: HashMap<&str, &ComponentSpec> =
            HashMap::with_capacity(self.components.len());
        for comp in &self.components {
            validate_identifier(&comp.id, "component.id")?;
            if comp.name.trim().is_empty() {
                return Err(InstallerError::ManifestValidation(format!(
                    "component '{}' must have a non-empty name",
                    comp.id
                )));
            }
            if component_map.insert(comp.id.as_str(), comp).is_some() {
                return Err(InstallerError::ManifestValidation(format!(
                    "duplicate component id '{}'",
                    comp.id
                )));
            }
        }

        for comp in &self.components {
            if let Some(parent_id) = &comp.parent {
                if parent_id == &comp.id {
                    return Err(InstallerError::ManifestValidation(format!(
                        "component '{}' cannot be its own parent",
                        comp.id
                    )));
                }
                if !component_map.contains_key(parent_id.as_str()) {
                    return Err(InstallerError::ManifestValidation(format!(
                        "component '{}' references unknown parent component '{parent_id}'",
                        comp.id
                    )));
                }
            }
            for dep in &comp.depends_on {
                if !component_map.contains_key(dep.as_str()) {
                    return Err(InstallerError::ManifestValidation(format!(
                        "component '{}' depends on unknown component '{dep}'",
                        comp.id
                    )));
                }
            }
        }
        detect_component_cycles(&self.components, &component_map)?;

        for shortcut in &self.shortcuts {
            validate_shortcut_name(&shortcut.name)?;
            if shortcut.target.trim().is_empty() {
                return Err(InstallerError::ManifestValidation(
                    "shortcut target must not be empty".to_owned(),
                ));
            }
            if let Some(arguments) = &shortcut.arguments {
                validate_template(arguments, "shortcuts.arguments", TemplateScope::PostInstall)?;
            }
            if let Some(working_dir) = &shortcut.working_dir {
                if working_dir.trim().is_empty() {
                    return Err(InstallerError::ManifestValidation(
                        "shortcut working_dir must not be empty when specified".to_owned(),
                    ));
                }
                validate_template(
                    working_dir,
                    "shortcuts.working_dir",
                    TemplateScope::PostInstall,
                )?;
            }
            if let Some(aumid) = &shortcut.app_user_model_id {
                validate_aumid(aumid)?;
            }
            validate_optional_component(&shortcut.component, &component_map, "shortcut")?;
        }

        for entry in &self.path_entries {
            validate_optional_component(&entry.component, &component_map, "path_entry")?;
        }

        for assoc in &self.file_associations {
            if !assoc.extension.starts_with('.') || assoc.extension.len() < 2 {
                return Err(InstallerError::ManifestValidation(format!(
                    "file association extension '{}' must start with '.' and have at least one character after it",
                    assoc.extension
                )));
            }
            if assoc.prog_id.trim().is_empty() {
                return Err(InstallerError::ManifestValidation(format!(
                    "file association '{}' must specify a non-empty prog_id",
                    assoc.extension
                )));
            }
            validate_optional_component(&assoc.component, &component_map, "file_association")?;
        }

        for reg in &self.registry_entries {
            if reg.subkey.trim().is_empty() {
                return Err(InstallerError::ManifestValidation(
                    "registry entry subkey must not be empty".to_owned(),
                ));
            }
            validate_template(
                &reg.subkey,
                "registry_entries.subkey",
                TemplateScope::PostInstall,
            )?;
            match &reg.value {
                RegistryValue::String(v) | RegistryValue::ExpandString(v) => {
                    validate_template(v, "registry_entries.value", TemplateScope::PostInstall)?;
                }
                RegistryValue::Dword(_) => {}
            }
            validate_optional_component(&reg.component, &component_map, "registry_entry")?;
        }

        for (phase_name, hooks) in [
            ("hooks.pre_install", &self.hooks.pre_install),
            ("hooks.post_install", &self.hooks.post_install),
            ("hooks.pre_uninstall", &self.hooks.pre_uninstall),
            ("hooks.post_uninstall", &self.hooks.post_uninstall),
        ] {
            for hook in hooks {
                validate_template(
                    &hook.program,
                    &format!("{phase_name}.program"),
                    TemplateScope::PostInstall,
                )?;
                for arg in &hook.args {
                    validate_template(
                        arg,
                        &format!("{phase_name}.args"),
                        TemplateScope::PostInstall,
                    )?;
                }
                if let Some(dir) = &hook.working_dir {
                    validate_template(
                        dir,
                        &format!("{phase_name}.working_dir"),
                        TemplateScope::PostInstall,
                    )?;
                }
            }
        }

        if let Some(color) = &self.theme.accent_color {
            validate_hex_color(color)?;
        }
        let _ = self.theme.icon_png_bytes()?;

        Ok(())
    }
}

fn validate_identifier(value: &str, field_name: &str) -> Result<()> {
    if value.is_empty() {
        return Err(InstallerError::ManifestValidation(format!(
            "{field_name} must not be empty"
        )));
    }
    if value.starts_with('.') || value.ends_with('.') || value.contains("..") {
        return Err(InstallerError::ManifestValidation(format!(
            "{field_name} '{value}' must not start/end with '.' or contain '..'"
        )));
    }
    let valid_chars = value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_'));
    if !valid_chars {
        return Err(InstallerError::ManifestValidation(format!(
            "{field_name} '{value}' contains invalid characters (allowed: ASCII alphanumeric, '.', '-', '_')"
        )));
    }
    Ok(())
}

fn validate_optional_component(
    component: &Option<String>,
    component_map: &HashMap<&str, &ComponentSpec>,
    context: &str,
) -> Result<()> {
    if let Some(comp_id) = component
        && !component_map.contains_key(comp_id.as_str())
    {
        return Err(InstallerError::ManifestValidation(format!(
            "{context} references unknown component '{comp_id}'"
        )));
    }
    Ok(())
}

fn detect_component_cycles<'a>(
    components: &'a [ComponentSpec],
    component_map: &HashMap<&'a str, &'a ComponentSpec>,
) -> Result<()> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum VisitState {
        Visiting,
        Visited,
    }

    fn dfs<'a>(
        id: &'a str,
        component_map: &HashMap<&'a str, &'a ComponentSpec>,
        states: &mut HashMap<&'a str, VisitState>,
        stack: &mut Vec<&'a str>,
    ) -> Result<()> {
        states.insert(id, VisitState::Visiting);
        stack.push(id);

        if let Some(spec) = component_map.get(id) {
            for dep in &spec.depends_on {
                let dep_key = dep.as_str();
                match states.get(dep_key).copied() {
                    Some(VisitState::Visiting) => {
                        let cycle_start =
                            stack.iter().position(|item| *item == dep_key).unwrap_or(0);
                        let mut cycle_nodes: Vec<&str> = stack[cycle_start..].to_vec();
                        cycle_nodes.push(dep_key);
                        return Err(InstallerError::ManifestValidation(format!(
                            "cyclic component dependency detected: {}",
                            cycle_nodes.join(" -> ")
                        )));
                    }
                    Some(VisitState::Visited) => {}
                    None => dfs(dep_key, component_map, states, stack)?,
                }
            }
        }

        stack.pop();
        states.insert(id, VisitState::Visited);
        Ok(())
    }

    let mut states: HashMap<&str, VisitState> = HashMap::with_capacity(components.len());
    let mut stack: Vec<&str> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::with_capacity(components.len());

    for comp in components {
        let id = comp.id.as_str();
        if seen.insert(id) && !states.contains_key(id) {
            dfs(id, component_map, &mut states, &mut stack)?;
        }
    }
    Ok(())
}

fn validate_hex_color(color: &str) -> Result<()> {
    let bytes = color.as_bytes();
    let is_valid =
        bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit);
    if !is_valid {
        return Err(InstallerError::ManifestValidation(format!(
            "theme.accent_color '{color}' must be in #RRGGBB format"
        )));
    }
    Ok(())
}

fn default_schema_version() -> u32 {
    CURRENT_SCHEMA_VERSION
}

const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

const MAX_AUMID_LEN: usize = 128;

pub fn validate_shortcut_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        return Err(InstallerError::ManifestValidation(
            "shortcut name must not be empty".to_owned(),
        ));
    }
    if name != name.trim() {
        return Err(InstallerError::ManifestValidation(format!(
            "shortcut name '{name}' must not have leading or trailing whitespace"
        )));
    }
    if name.ends_with('.') {
        return Err(InstallerError::ManifestValidation(format!(
            "shortcut name '{name}' must not end with a trailing dot"
        )));
    }
    if name == "." || name.contains("..") {
        return Err(InstallerError::ManifestValidation(format!(
            "shortcut name '{name}' must not contain path traversal segments"
        )));
    }
    if name.chars().any(|ch| {
        ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return Err(InstallerError::ManifestValidation(format!(
            "shortcut name '{name}' contains invalid path or filename characters"
        )));
    }
    let stem = name.split('.').next().unwrap_or(name);
    if WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        return Err(InstallerError::ManifestValidation(format!(
            "shortcut name '{name}' uses a reserved Windows device name"
        )));
    }
    Ok(())
}

pub fn validate_aumid(aumid: &str) -> Result<()> {
    if aumid.trim().is_empty() {
        return Err(InstallerError::ManifestValidation(
            "shortcut app_user_model_id must not be empty when specified".to_owned(),
        ));
    }
    if aumid.chars().count() > MAX_AUMID_LEN {
        return Err(InstallerError::ManifestValidation(format!(
            "shortcut app_user_model_id '{aumid}' exceeds {MAX_AUMID_LEN} characters"
        )));
    }
    if aumid
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '/' | '\\'))
    {
        return Err(InstallerError::ManifestValidation(format!(
            "shortcut app_user_model_id '{aumid}' must not contain whitespace, control characters, or path separators"
        )));
    }
    Ok(())
}

#[must_use]
pub fn derive_default_aumid(app_id: &str) -> String {
    let mut out = String::with_capacity(app_id.len().min(MAX_AUMID_LEN));
    for ch in app_id.chars() {
        let mapped = if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            ch
        } else {
            '_'
        };
        if out.len() < MAX_AUMID_LEN {
            out.push(mapped);
        } else {
            break;
        }
    }
    let trimmed = out.trim_matches('.');
    if trimmed.is_empty() {
        "UnboundInstaller.App".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires &T signature"
)]
fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires &T signature"
)]
fn is_false(value: &bool) -> bool {
    !*value
}

fn default_true() -> bool {
    true
}

fn default_dir_user() -> String {
    r"%LOCALAPPDATA%\Programs\{app_id}".to_owned()
}

fn default_dir_machine() -> String {
    r"%PROGRAMFILES%\{app_name}".to_owned()
}

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(BASE64_ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        out.push(BASE64_ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(BASE64_ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_ALPHABET[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn decode_base64(input: &str) -> Result<Vec<u8>> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return Err(InstallerError::ManifestValidation(
            "theme.icon_png_base64 has invalid base64 length".to_owned(),
        ));
    }

    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for (chunk_idx, chunk) in clean.as_chunks::<4>().0.iter().enumerate() {
        let is_last = (chunk_idx + 1) * 4 == clean.len();
        let v0 = decode_base64_char(chunk[0])?;
        let v1 = decode_base64_char(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';

        if (pad2 && !pad3) || ((pad2 || pad3) && !is_last) {
            return Err(InstallerError::ManifestValidation(
                "theme.icon_png_base64 has malformed base64 padding".to_owned(),
            ));
        }

        let v2 = if pad2 {
            0
        } else {
            decode_base64_char(chunk[2])?
        };
        let v3 = if pad3 {
            0
        } else {
            decode_base64_char(chunk[3])?
        };

        out.push((v0 << 2) | (v1 >> 4));
        if !pad2 {
            out.push((v1 << 4) | (v2 >> 2));
        }
        if !pad3 {
            out.push((v2 << 6) | v3);
        }
    }

    Ok(out)
}

fn decode_base64_char(byte: u8) -> Result<u8> {
    match byte {
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'a'..=b'z' => Ok(byte - b'a' + 26),
        b'0'..=b'9' => Ok(byte - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(InstallerError::ManifestValidation(format!(
            "theme.icon_png_base64 contains invalid byte 0x{byte:02x}"
        ))),
    }
}
