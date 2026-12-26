use std::ffi::OsString;
use std::path::PathBuf;

use std::str::FromStr;

use crate::engine::InstallAction;
use crate::error::{InstallerError, Result};
use crate::manifest::InstallScope;
use crate::storage::StorageCategory;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ExitCode {
    Success = 0,
    GeneralError = 1,
    InvalidArguments = 2,
    ElevationRequired = 3,
    ProcessRunning = 4,
    InsufficientDiskSpace = 5,
    IntegrityError = 6,
    Cancelled = 7,
    AlreadyInstalled = 8,
}

impl ExitCode {
    #[must_use]
    pub const fn code(self) -> i32 {
        self as i32
    }
}

impl From<ExitCode> for std::process::ExitCode {
    fn from(value: ExitCode) -> Self {
        Self::from(value as u8)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactsSubcommand {
    Query {
        json: bool,
    },
    Apply {
        json: bool,
        plan_file: Option<PathBuf>,
        result_file: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeCliArgs {
    pub silent: bool,
    pub dir: Option<PathBuf>,
    pub scope: Option<InstallScope>,
    pub components: Option<Vec<String>>,
    pub action: Option<InstallAction>,
    pub no_shortcuts: bool,
    pub desktop_shortcut: Option<bool>,
    pub start_menu_shortcut: Option<bool>,
    pub remove_data: bool,
    pub keep_cache: bool,
    pub remove_categories: Option<Vec<StorageCategory>>,
    pub no_path: bool,
    pub dry_run: bool,
    pub force: bool,
    pub close_running: bool,
    pub log: Option<PathBuf>,
    pub package: Option<PathBuf>,
    pub help: bool,
    pub version: bool,
    pub uninstall_relay: Option<(u32, PathBuf)>,
    pub cleanup_orphan: Option<(u32, PathBuf)>,
    pub cleanup_dir: Option<PathBuf>,
    pub artifacts: Option<ArtifactsSubcommand>,
    pub visual_scene: Option<String>,
    pub visual_lang: Option<String>,
    pub visual_theme: Option<String>,
}

impl RuntimeCliArgs {
    pub fn parse_args<I, S>(args: I) -> Result<Self>
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        let mut parsed = Self::default();
        let mut iter = args.into_iter().map(Into::into);

        while let Some(raw_arg) = iter.next() {
            let arg = raw_arg.to_string_lossy();
            match arg.as_ref() {
                "--silent" | "-S" => parsed.silent = true,
                "--no-shortcuts" => parsed.no_shortcuts = true,
                "--desktop-shortcut" => set_shortcut_flag(
                    &mut parsed.desktop_shortcut,
                    true,
                    "--desktop-shortcut",
                    "--no-desktop-shortcut",
                )?,
                "--no-desktop-shortcut" => set_shortcut_flag(
                    &mut parsed.desktop_shortcut,
                    false,
                    "--desktop-shortcut",
                    "--no-desktop-shortcut",
                )?,
                "--start-menu-shortcut" => set_shortcut_flag(
                    &mut parsed.start_menu_shortcut,
                    true,
                    "--start-menu-shortcut",
                    "--no-start-menu-shortcut",
                )?,
                "--no-start-menu-shortcut" => set_shortcut_flag(
                    &mut parsed.start_menu_shortcut,
                    false,
                    "--start-menu-shortcut",
                    "--no-start-menu-shortcut",
                )?,
                "--remove-data" => parsed.remove_data = true,
                "--keep-cache" => parsed.keep_cache = true,
                "--remove-categories" => {
                    let val = next_value(&mut iter, "--remove-categories")?;
                    parsed.remove_categories =
                        Some(parse_storage_categories(&val.to_string_lossy())?);
                }
                "--no-path" => parsed.no_path = true,
                "--dry-run" => parsed.dry_run = true,
                "--force" => parsed.force = true,
                "--close-running" => parsed.close_running = true,
                "--help" | "-h" => parsed.help = true,
                "--version" | "-V" => parsed.version = true,
                "--uninstall" => set_action(&mut parsed.action, InstallAction::Uninstall)?,
                "--repair" => set_action(&mut parsed.action, InstallAction::Repair)?,
                "--upgrade" => set_action(&mut parsed.action, InstallAction::Upgrade)?,
                "--modify" => set_action(&mut parsed.action, InstallAction::Modify)?,
                "--dir" => {
                    let val = next_value(&mut iter, "--dir")?;
                    parsed.dir = Some(PathBuf::from(val));
                }
                "--scope" => {
                    let val = next_value(&mut iter, "--scope")?;
                    parsed.scope = Some(parse_scope(&val.to_string_lossy())?);
                }
                "--components" => {
                    let val = next_value(&mut iter, "--components")?;
                    parsed.components = Some(parse_components(&val.to_string_lossy())?);
                }
                "--log" => {
                    let val = next_value(&mut iter, "--log")?;
                    parsed.log = Some(PathBuf::from(val));
                }
                "--package" => {
                    let val = next_value(&mut iter, "--package")?;
                    parsed.package = Some(PathBuf::from(val));
                }
                "--uninstall-relay" => {
                    let pid_raw = next_value(&mut iter, "--uninstall-relay")?;
                    let pid = parse_pid(&pid_raw.to_string_lossy(), "--uninstall-relay")?;
                    let orig_exe = next_value(&mut iter, "--uninstall-relay")?;
                    parsed.uninstall_relay = Some((pid, PathBuf::from(orig_exe)));
                }
                "--cleanup-orphan" => {
                    let pid_raw = next_value(&mut iter, "--cleanup-orphan")?;
                    let pid = parse_pid(&pid_raw.to_string_lossy(), "--cleanup-orphan")?;
                    let target = next_value(&mut iter, "--cleanup-orphan")?;
                    parsed.cleanup_orphan = Some((pid, PathBuf::from(target)));
                }
                "--cleanup-dir" => {
                    let val = next_value(&mut iter, "--cleanup-dir")?;
                    parsed.cleanup_dir = Some(PathBuf::from(val));
                }
                "--visual-scene" => {
                    let val = next_value(&mut iter, "--visual-scene")?;
                    parsed.visual_scene = Some(val.to_string_lossy().into_owned());
                }
                "--visual-lang" => {
                    let val = next_value(&mut iter, "--visual-lang")?;
                    parsed.visual_lang = Some(val.to_string_lossy().into_owned());
                }
                "--visual-theme" => {
                    let val = next_value(&mut iter, "--visual-theme")?;
                    parsed.visual_theme = Some(val.to_string_lossy().into_owned());
                }
                "artifacts" => {
                    if parsed.artifacts.is_some() {
                        return Err(InstallerError::InvalidArguments(
                            "duplicate 'artifacts' subcommand".to_owned(),
                        ));
                    }
                    parse_artifacts_subcommand(&mut iter, &mut parsed)?;
                }
                other => {
                    if let Some(val) = other.strip_prefix("--dir=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--dir requires a non-empty path".to_owned(),
                            ));
                        }
                        parsed.dir = Some(PathBuf::from(val));
                    } else if let Some(val) = other.strip_prefix("--visual-scene=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--visual-scene requires a non-empty scene name".to_owned(),
                            ));
                        }
                        parsed.visual_scene = Some(val.to_owned());
                    } else if let Some(val) = other.strip_prefix("--visual-lang=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--visual-lang requires a non-empty language code".to_owned(),
                            ));
                        }
                        parsed.visual_lang = Some(val.to_owned());
                    } else if let Some(val) = other.strip_prefix("--visual-theme=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--visual-theme requires a non-empty theme mode".to_owned(),
                            ));
                        }
                        parsed.visual_theme = Some(val.to_owned());
                    } else if let Some(val) = other.strip_prefix("--scope=") {
                        parsed.scope = Some(parse_scope(val)?);
                    } else if let Some(val) = other.strip_prefix("--components=") {
                        parsed.components = Some(parse_components(val)?);
                    } else if let Some(val) = other.strip_prefix("--log=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--log requires a non-empty file path".to_owned(),
                            ));
                        }
                        parsed.log = Some(PathBuf::from(val));
                    } else if let Some(val) = other.strip_prefix("--package=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--package requires a non-empty file path".to_owned(),
                            ));
                        }
                        parsed.package = Some(PathBuf::from(val));
                    } else if let Some(val) = other.strip_prefix("--remove-categories=") {
                        parsed.remove_categories = Some(parse_storage_categories(val)?);
                    } else if let Some(val) = other.strip_prefix("--cleanup-dir=") {
                        if val.is_empty() {
                            return Err(InstallerError::InvalidArguments(
                                "--cleanup-dir requires a non-empty path".to_owned(),
                            ));
                        }
                        parsed.cleanup_dir = Some(PathBuf::from(val));
                    } else {
                        return Err(InstallerError::InvalidArguments(format!(
                            "unknown argument: {other}"
                        )));
                    }
                }
            }
        }

        if parsed.artifacts.is_some() && !parsed.help && has_conflicting_install_flags(&parsed) {
            return Err(InstallerError::InvalidArguments(
                "'artifacts' subcommand cannot be combined with install or uninstall flags"
                    .to_owned(),
            ));
        }

        Ok(parsed)
    }

    #[must_use]
    pub fn help_text(program_name: &str) -> String {
        format!(
            "Usage: {program_name} [OPTIONS]\n\n\
             Options:\n\
               -S, --silent                 Run in headless silent mode\n\
                   --dir <PATH>             Override target installation directory\n\
                   --scope <user|machine>   Set installation scope\n\
                   --components <A,B>       Comma-separated list of component IDs\n\
                   --uninstall              Uninstall existing installation\n\
                   --repair                 Repair existing installation\n\
                   --upgrade                Upgrade existing installation\n\
                   --modify                 Modify installed components\n\
                   --no-shortcuts           Skip creating all shortcuts\n\
                   --desktop-shortcut       Force creating desktop shortcuts\n\
                   --no-desktop-shortcut    Skip creating desktop shortcuts\n\
                   --start-menu-shortcut    Force creating start menu shortcuts\n\
                   --no-start-menu-shortcut Skip creating start menu shortcuts\n\
                   --remove-data            Also remove user data and config on uninstall\n\
                   --keep-cache             Keep regenerable cache/log directories on uninstall\n\
                   --remove-categories <L>  Comma-separated storage categories to remove on uninstall\n\
                   --no-path                Skip modifying PATH\n\
                   --dry-run                Validate and simulate without modifying system\n\
                   --force                  Force operation even if warnings/conflicts exist\n\
                  --close-running          Automatically close running target processes\n\
                   --log <FILE>             Write execution log to file\n\
                   --package <FILE>         Use external UPKG package file\n\
               -h, --help                   Show this help message\n\
               -V, --version                Show version information\n\n\
             Maintenance Subcommands:\n\
               artifacts query --json [--dir <PATH>]\n\
                                            Query declared installation artifacts as JSON\n\
               artifacts apply [--json] [--dir <PATH>] [--plan-file <FILE>] [--result-file <FILE>]\n\
                                            Apply an installation artifacts plan from file or stdin\n"
        )
    }
}

fn parse_artifacts_subcommand(
    iter: &mut impl Iterator<Item = OsString>,
    parsed: &mut RuntimeCliArgs,
) -> Result<()> {
    let Some(sub_raw) = iter.next() else {
        return Err(InstallerError::InvalidArguments(
            "subcommand 'artifacts' requires an action ('query' or 'apply')".to_owned(),
        ));
    };
    let sub = sub_raw.to_string_lossy();
    match sub.as_ref() {
        "--help" | "-h" => {
            parsed.help = true;
            Ok(())
        }
        "query" => {
            let mut json = false;
            while let Some(raw_arg) = iter.next() {
                let arg = raw_arg.to_string_lossy();
                match arg.as_ref() {
                    "--json" => json = true,
                    "--help" | "-h" => parsed.help = true,
                    "--dir" => {
                        let val = next_value(iter, "--dir")?;
                        parsed.dir = Some(PathBuf::from(val));
                    }
                    "--log" => {
                        let val = next_value(iter, "--log")?;
                        parsed.log = Some(PathBuf::from(val));
                    }
                    other => {
                        if let Some(val) = other.strip_prefix("--dir=") {
                            if val.is_empty() {
                                return Err(InstallerError::InvalidArguments(
                                    "--dir requires a non-empty path".to_owned(),
                                ));
                            }
                            parsed.dir = Some(PathBuf::from(val));
                        } else if let Some(val) = other.strip_prefix("--log=") {
                            if val.is_empty() {
                                return Err(InstallerError::InvalidArguments(
                                    "--log requires a non-empty file path".to_owned(),
                                ));
                            }
                            parsed.log = Some(PathBuf::from(val));
                        } else {
                            return Err(InstallerError::InvalidArguments(format!(
                                "unknown argument for 'artifacts query': {other}"
                            )));
                        }
                    }
                }
            }
            parsed.artifacts = Some(ArtifactsSubcommand::Query { json });
            Ok(())
        }
        "apply" => {
            let mut json = false;
            let mut plan_file: Option<PathBuf> = None;
            let mut result_file: Option<PathBuf> = None;
            while let Some(raw_arg) = iter.next() {
                let arg = raw_arg.to_string_lossy();
                match arg.as_ref() {
                    "--json" => json = true,
                    "--help" | "-h" => parsed.help = true,
                    "--dir" => {
                        let val = next_value(iter, "--dir")?;
                        parsed.dir = Some(PathBuf::from(val));
                    }
                    "--plan-file" => {
                        let val = next_value(iter, "--plan-file")?;
                        plan_file = Some(PathBuf::from(val));
                    }
                    "--result-file" => {
                        let val = next_value(iter, "--result-file")?;
                        result_file = Some(PathBuf::from(val));
                    }
                    "--log" => {
                        let val = next_value(iter, "--log")?;
                        parsed.log = Some(PathBuf::from(val));
                    }
                    other => {
                        if let Some(val) = other.strip_prefix("--dir=") {
                            if val.is_empty() {
                                return Err(InstallerError::InvalidArguments(
                                    "--dir requires a non-empty path".to_owned(),
                                ));
                            }
                            parsed.dir = Some(PathBuf::from(val));
                        } else if let Some(val) = other.strip_prefix("--plan-file=") {
                            if val.is_empty() {
                                return Err(InstallerError::InvalidArguments(
                                    "--plan-file requires a non-empty file path".to_owned(),
                                ));
                            }
                            plan_file = Some(PathBuf::from(val));
                        } else if let Some(val) = other.strip_prefix("--result-file=") {
                            if val.is_empty() {
                                return Err(InstallerError::InvalidArguments(
                                    "--result-file requires a non-empty file path".to_owned(),
                                ));
                            }
                            result_file = Some(PathBuf::from(val));
                        } else if let Some(val) = other.strip_prefix("--log=") {
                            if val.is_empty() {
                                return Err(InstallerError::InvalidArguments(
                                    "--log requires a non-empty file path".to_owned(),
                                ));
                            }
                            parsed.log = Some(PathBuf::from(val));
                        } else {
                            return Err(InstallerError::InvalidArguments(format!(
                                "unknown argument for 'artifacts apply': {other}"
                            )));
                        }
                    }
                }
            }
            parsed.artifacts = Some(ArtifactsSubcommand::Apply {
                json,
                plan_file,
                result_file,
            });
            Ok(())
        }
        other => Err(InstallerError::InvalidArguments(format!(
            "unknown 'artifacts' subcommand '{other}', expected 'query' or 'apply'"
        ))),
    }
}

fn has_conflicting_install_flags(args: &RuntimeCliArgs) -> bool {
    args.silent
        || args.action.is_some()
        || args.scope.is_some()
        || args.components.is_some()
        || args.no_shortcuts
        || args.desktop_shortcut.is_some()
        || args.start_menu_shortcut.is_some()
        || args.remove_data
        || args.keep_cache
        || args.remove_categories.is_some()
        || args.no_path
        || args.dry_run
        || args.force
        || args.close_running
        || args.package.is_some()
        || args.uninstall_relay.is_some()
        || args.cleanup_orphan.is_some()
        || args.cleanup_dir.is_some()
}

fn next_value(iter: &mut impl Iterator<Item = OsString>, flag: &str) -> Result<OsString> {
    match iter.next() {
        Some(val) if !val.is_empty() => Ok(val),
        _ => Err(InstallerError::InvalidArguments(format!(
            "option {flag} requires a value"
        ))),
    }
}

fn set_shortcut_flag(
    slot: &mut Option<bool>,
    value: bool,
    enable_flag: &str,
    disable_flag: &str,
) -> Result<()> {
    if let Some(existing) = *slot
        && existing != value
    {
        return Err(InstallerError::InvalidArguments(format!(
            "conflicting shortcut flags: {enable_flag} and {disable_flag}"
        )));
    }
    *slot = Some(value);
    Ok(())
}

fn set_action(slot: &mut Option<InstallAction>, action: InstallAction) -> Result<()> {
    if let Some(existing) = *slot
        && existing != action
    {
        return Err(InstallerError::InvalidArguments(format!(
            "conflicting action flags: {existing:?} and {action:?}"
        )));
    }
    *slot = Some(action);
    Ok(())
}

fn parse_scope(value: &str) -> Result<InstallScope> {
    match value.to_ascii_lowercase().as_str() {
        "user" | "per_user" | "per-user" => Ok(InstallScope::PerUser),
        "machine" | "per_machine" | "per-machine" => Ok(InstallScope::PerMachine),
        _ => Err(InstallerError::InvalidArguments(format!(
            "invalid scope '{value}', expected 'user' or 'machine'"
        ))),
    }
}

fn parse_components(value: &str) -> Result<Vec<String>> {
    let items: Vec<String> = value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if items.is_empty() {
        return Err(InstallerError::InvalidArguments(
            "--components requires at least one component id".to_owned(),
        ));
    }
    Ok(items)
}

fn parse_pid(value: &str, flag: &str) -> Result<u32> {
    value.trim().parse::<u32>().map_err(|_| {
        InstallerError::InvalidArguments(format!(
            "option {flag} requires a valid numeric process id, got '{value}'"
        ))
    })
}

fn parse_storage_categories(value: &str) -> Result<Vec<StorageCategory>> {
    let mut categories = Vec::new();
    for raw in value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        let cat = StorageCategory::from_str(raw)?;
        if !categories.contains(&cat) {
            categories.push(cat);
        }
    }
    if categories.is_empty() {
        return Err(InstallerError::InvalidArguments(
            "--remove-categories requires at least one storage category".to_owned(),
        ));
    }
    Ok(categories)
}
