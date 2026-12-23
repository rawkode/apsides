mod files;

use crate::{Result, cli, report};
use files::{PROJECT_FILES, SDK_FILES};
use serde_json::json;
use std::{
    env, fs,
    io::Write as _,
    path::{Path, PathBuf},
};

const VALUES_FILE: &str = "release.values.json";

/// Create one modest TypeScript authoring project in an empty file namespace.
///
/// # Errors
/// Rejects existing generated paths, unavailable compiler assets, source-lock
/// failures, symlinks and filesystem races without overwriting files.
pub fn command(arguments: &cli::Init) -> Result<()> {
    let destination = destination(&arguments.directory)?;
    initialize(&destination, arguments.gitops)?;
    let mut receipt = json!({
        "status": "initialized",
        "directory": destination,
        "entry": "program.tsx",
        "sourceLock": "apsides.lock.json"
    });
    if arguments.gitops {
        receipt["values"] = json!(VALUES_FILE);
    }
    report::emit(&receipt)
}

pub(super) fn destination(requested: &Path) -> Result<PathBuf> {
    let absolute = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        env::current_dir()?.join(requested)
    };
    match fs::symlink_metadata(&absolute) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err("init directory must be a real directory".into());
            }
            Ok(absolute.canonicalize()?)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = absolute
                .parent()
                .ok_or("init directory must have an existing parent")?
                .canonicalize()?;
            let name = absolute
                .file_name()
                .ok_or("init directory name is invalid")?;
            Ok(parent.join(name))
        }
        Err(error) => Err(error.into()),
    }
}

fn initialize(destination: &Path, gitops: bool) -> Result<()> {
    create(destination, |stage| {
        let program = if gitops {
            fs::write(stage.join(VALUES_FILE), files::VALUES)?;
            files::GITOPS
        } else {
            files::PROGRAM
        };
        fs::write(stage.join("program.tsx"), program)?;
        generate_source_lock(stage)
    })
}

/// Prepare all files in a private staging tree, and publish only a complete project.
pub(super) fn create<T>(
    destination: &Path,
    generate: impl FnOnce(&Path) -> Result<T>,
) -> Result<T> {
    reject_existing_outputs(destination)?;
    let parent = destination
        .parent()
        .ok_or("init directory must have an existing parent")?;
    let stage = create_stage(parent)?;
    let result = (|| {
        write_stage(&stage)?;
        let result = generate(&stage)?;
        publish(&stage, destination)?;
        Ok(result)
    })();
    let _ = fs::remove_dir_all(&stage);
    result
}

fn reject_existing_outputs(destination: &Path) -> Result<()> {
    for name in PROJECT_FILES.iter().map(|(name, _)| *name).chain([
        "program.tsx",
        "apsides.lock.json",
        ".aps",
    ]) {
        if fs::symlink_metadata(destination.join(name)).is_ok() {
            return Err(format!("init refuses to overwrite {name}").into());
        }
    }
    Ok(())
}

fn create_stage(parent: &Path) -> Result<PathBuf> {
    for attempt in 0_u8..100 {
        let path = parent.join(format!(".aps-init-{}-{attempt}", std::process::id()));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    Err("unable to allocate an init staging directory".into())
}

fn write_stage(stage: &Path) -> Result<()> {
    for (name, contents) in PROJECT_FILES {
        fs::write(stage.join(name), contents)?;
    }
    write_sdk(stage)
}

pub(super) fn write_sdk(stage: &Path) -> Result<()> {
    let sdk = stage.join(".aps/sdk");
    fs::create_dir_all(&sdk)?;
    for (name, contents) in SDK_FILES {
        fs::write(sdk.join(name), contents)?;
    }
    copy_kubernetes_modules(&sdk.join("api"))
}

/// Copies the generated `<group>/<version>.ts` modules.
fn copy_kubernetes_modules(destination: &Path) -> Result<()> {
    let source = crate::assets::root()?.join("packages/kubernetes/src/api");
    for group in fs::read_dir(&source).map_err(|_| "Apsides Kubernetes modules are unavailable")? {
        let group = group?;
        if !group.file_type()?.is_dir() {
            continue;
        }
        let target = destination.join(group.file_name());
        fs::create_dir_all(&target)?;
        for version in fs::read_dir(group.path())? {
            let version = version?;
            if !version.file_type()?.is_file() {
                return Err("Apsides Kubernetes modules are invalid".into());
            }
            fs::copy(version.path(), target.join(version.file_name()))?;
        }
    }
    Ok(())
}

fn generate_source_lock(stage: &Path) -> Result<()> {
    let mut command = crate::bun::script("source-lock.ts")?;
    command.arg(stage.join("program.tsx"));
    if stage.join(VALUES_FILE).try_exists()? {
        command.arg(stage.join(VALUES_FILE));
    }
    let status = command.status()?;
    if !status.success() {
        return Err("source lock generation failed".into());
    }
    Ok(())
}

fn publish(stage: &Path, destination: &Path) -> Result<()> {
    reject_existing_outputs(destination)?;
    // Publish top-level source modules alongside the entry and its lock.
    // The importer also stages its private desired.json and review metadata.
    // Use directory entries, never untrusted paths from a manifest.
    let mut modules = Vec::new();
    for item in fs::read_dir(stage)? {
        let item = item?;
        let name = item
            .file_name()
            .into_string()
            .map_err(|_| "invalid source name")?;
        // Match the source lock's case-sensitive TypeScript module extensions.
        let module = matches!(
            Path::new(&name).extension().and_then(|ext| ext.to_str()),
            Some("ts" | "tsx")
        );
        if name == "program.tsx" || (name != VALUES_FILE && !module) {
            continue;
        }
        if !item.file_type()?.is_file() || fs::symlink_metadata(destination.join(&name)).is_ok() {
            return Err(format!("refusing to overwrite {name}").into());
        }
        modules.push(name);
    }
    modules.sort();
    let destination_created = match fs::create_dir(destination) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(error.into()),
    };
    let mut created = Vec::new();
    let result = (|| {
        let generated = destination.join(".aps");
        fs::rename(stage.join(".aps"), &generated)?;
        created.push(generated);
        for name in PROJECT_FILES
            .iter()
            .map(|(name, _)| *name)
            .chain(modules.iter().map(String::as_str))
            .chain(["program.tsx", "apsides.lock.json"])
        {
            let target = destination.join(name);
            copy_exclusive(&stage.join(name), &target)?;
            created.push(target);
        }
        Ok(())
    })();
    if let Err(error) = result {
        for path in created.iter().rev() {
            if path.is_dir() {
                let _ = fs::remove_dir_all(path);
            } else {
                let _ = fs::remove_file(path);
            }
        }
        if destination_created {
            let _ = fs::remove_dir(destination);
        }
        return Err(error);
    }
    Ok(())
}

fn copy_exclusive(source: &Path, destination: &Path) -> Result<()> {
    let contents = fs::read(source)?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    if let Err(error) = output.write_all(&contents) {
        drop(output);
        let _ = fs::remove_file(destination);
        return Err(error.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use sha2::{Digest as _, Sha256};
    use std::process::Command;

    #[test]
    fn scaffold_is_locked_and_typechecks_outside_the_repository() -> Result<()> {
        check_scaffold(false)?;
        check_scaffold(true)
    }

    fn check_scaffold(gitops: bool) -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let project = temporary.path().join("hello");
        initialize(&project, gitops)?;

        let lock: Value = serde_json::from_slice(&fs::read(project.join("apsides.lock.json"))?)?;
        let program = fs::read(project.join("program.tsx"))?;
        assert_eq!(lock["entry"], "program.tsx");
        assert_eq!(
            lock["inputs"].as_array().map(Vec::len),
            Some(1 + usize::from(gitops))
        );
        assert_eq!(project.join(VALUES_FILE).exists(), gitops);
        if gitops {
            let values = fs::read(project.join(VALUES_FILE))?;
            assert_eq!(lock["inputs"][1]["path"], VALUES_FILE);
            assert_eq!(
                lock["inputs"][1]["sha256"],
                format!("{:x}", Sha256::digest(values))
            );
        }
        assert_eq!(
            lock["inputs"][0]["sha256"],
            format!("{:x}", Sha256::digest(program))
        );
        assert!(project.join(".aps/sdk/index.ts").is_file());
        assert!(project.join(".aps/sdk/api/apps/v1.ts").is_file());
        assert_eq!(fs::read_to_string(project.join(".gitignore"))?, ".aps/\n");

        let status = Command::new("bun")
            .args(["--no-install", "--no-env-file"])
            .arg(crate::assets::root()?.join("node_modules/typescript/bin/tsc"))
            .args(["--project", "tsconfig.json"])
            .current_dir(&project)
            .status()?;
        assert!(status.success());
        Ok(())
    }

    #[test]
    fn existing_project_file_is_never_overwritten() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let project = temporary.path().join("hello");
        fs::create_dir(&project)?;
        fs::write(project.join("program.tsx"), "keep me")?;

        assert!(initialize(&project, false).is_err());
        assert_eq!(fs::read_to_string(project.join("program.tsx"))?, "keep me");
        assert!(!project.join(".aps").exists());
        assert!(!project.join("apsides.lock.json").exists());
        Ok(())
    }

    #[test]
    fn imported_modules_publish_together_and_preserve_existing_files() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let project = temporary.path().join("imported");
        fs::create_dir(&project)?;
        let blocker = project.join("resources-2.tsx");
        fs::write(&blocker, "local changes")?;
        let stage = temporary.path().join("stage");
        fs::create_dir(&stage)?;
        write_stage(&stage)?;
        let modules = [
            "resources.ts",
            "resources-1.tsx",
            "resources-2.tsx",
            "program.tsx",
            "apsides.lock.json",
        ];
        for name in modules {
            fs::write(stage.join(name), name)?;
        }
        let private = [
            "desired.json",
            "notes.TS",
            "notes.TSX",
            "data.ts.bak",
            ".ts",
        ];
        for name in private {
            fs::write(stage.join(name), "private scratch data")?;
        }
        assert!(publish(&stage, &project).is_err());
        assert_eq!(fs::read_to_string(&blocker)?, "local changes");
        assert_eq!(fs::read_dir(&project)?.count(), 1);
        let fresh = temporary.path().join("fresh");
        publish(&stage, &fresh)?;
        for name in modules {
            assert_eq!(fs::read_to_string(fresh.join(name))?, name);
        }
        for name in private {
            assert!(!fresh.join(name).exists());
        }
        Ok(())
    }

    #[test]
    fn gitops_preserves_existing_values_without_a_partial_project() -> Result<()> {
        let project = tempfile::tempdir()?;
        let values = project.path().join(VALUES_FILE);
        fs::write(&values, "keep me")?;
        assert!(initialize(project.path(), true).is_err());
        assert_eq!(fs::read_to_string(values)?, "keep me");
        assert_eq!(fs::read_dir(project.path())?.count(), 1);
        Ok(())
    }
}
