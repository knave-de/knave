use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    process::Command,
};

use knave_config::plugins::PluginGrant;
use serde::Deserialize;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
struct Index {
    plugins: BTreeMap<String, Entry>,
}

#[derive(Deserialize)]
struct Entry {
    source: String,
    version: String,
    #[serde(default)]
    grants: BTreeSet<PluginGrant>,
    platforms: BTreeMap<String, Package>,
}

#[derive(Deserialize)]
struct Package {
    executable: File,
    #[serde(default)]
    resources: BTreeMap<PathBuf, File>,
}

#[derive(Deserialize)]
struct File {
    url: String,
    sha256: String,
}

fn index() -> Result<Index> {
    Ok(toml::from_str(include_str!(
        "../../../../plugins/registry/index.toml"
    ))?)
}

pub fn list() -> Result<()> {
    for (id, entry) in index()?.plugins {
        println!("{id}\t{}\t{}", entry.version, entry.source);
    }
    Ok(())
}

fn data_root() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Ok(path.join("knave/plugins"));
    }
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(PathBuf::from(home).join(".local/share/knave/plugins"))
}

fn package(entry: &Entry) -> Result<&Package> {
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    Ok(entry
        .platforms
        .get(&platform)
        .ok_or("plugin does not support this platform")?)
}

fn digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn command(id: &str) -> Result<PathBuf> {
    let registry = index()?;
    if !registry.plugins.contains_key(id) {
        return Err("unknown registry plugin".into());
    }
    let root = data_root()?.join(id);
    let installed = fs::read_to_string(root.join("active"))?;
    if !safe_component(&installed) {
        return Err("invalid installed plugin release".into());
    }
    let path = root.join(installed).join("plugin");
    if !path.is_file() {
        return Err("plugin release is not installed".into());
    }
    Ok(path)
}

pub fn allows(id: &str, grant: PluginGrant) -> bool {
    index().is_ok_and(|index| {
        index
            .plugins
            .get(id)
            .is_some_and(|entry| entry.grants.contains(&grant))
    })
}

fn safe_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() < 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        && value != "."
        && value != ".."
}

pub fn install(id: &str) -> Result<()> {
    let registry = index()?;
    let entry = registry.plugins.get(id).ok_or("unknown registry plugin")?;
    let package = package(entry)?;
    let release = format!("{}-{}", entry.version, package.executable.sha256);
    if !safe_component(id)
        || !safe_component(&release)
        || !digest(&package.executable.sha256)
        || package.resources.len() > 32
    {
        return Err("invalid registry package".into());
    }
    let root = data_root()?.join(id);
    install_package(&root, &release, package, download)
}

fn install_package(
    root: &Path,
    release: &str,
    package: &Package,
    fetch: impl Fn(&File, &Path) -> Result<()>,
) -> Result<()> {
    use std::io::Write;
    fs::create_dir_all(root)?;
    let destination = root.join(release);
    if !destination.join("plugin").is_file() {
        let staging = tempfile::tempdir_in(root)?;
        let executable = staging.path().join("plugin");
        fetch(&package.executable, &executable)?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
        for (relative, file) in &package.resources {
            if relative.as_os_str().is_empty()
                || relative
                    .components()
                    .any(|part| !matches!(part, Component::Normal(_)))
            {
                return Err("invalid resource path".into());
            }
            let target = staging.path().join("resources").join(relative);
            fs::create_dir_all(target.parent().expect("resource has a parent directory"))?;
            fetch(file, &target)?;
        }
        if let Err(error) = fs::rename(staging.path(), &destination)
            && !destination.join("plugin").is_file()
        {
            return Err(error.into());
        }
    }
    let mut marker = tempfile::NamedTempFile::new_in(root)?;
    marker.write_all(release.as_bytes())?;
    marker.as_file().sync_all()?;
    marker.persist(root.join("active"))?;
    Ok(())
}

fn download(file: &File, target: &Path) -> Result<()> {
    if !file.url.starts_with("https://") || !digest(&file.sha256) {
        return Err("registry artifacts require an HTTPS URL and SHA-256 checksum".into());
    }
    let status = Command::new("curl")
        .args([
            "--disable",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            "120",
            "--max-filesize",
            "134217728",
            "--output",
        ])
        .arg(target)
        .arg("--")
        .arg(&file.url)
        .status()?;
    if !status.success() {
        return Err("download failed".into());
    }
    verify(file, target)
}

fn verify(file: &File, target: &Path) -> Result<()> {
    let output = Command::new("sha256sum").arg("--").arg(target).output()?;
    let checksum = output
        .stdout
        .split(|byte| byte.is_ascii_whitespace())
        .next()
        .unwrap_or_default();
    if !output.status.success() || !checksum.eq_ignore_ascii_case(file.sha256.as_bytes()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "registry artifact checksum mismatch",
        )
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_update_publishes_only_on_success() {
        let root = tempfile::tempdir().unwrap();
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let package = Package {
            executable: File {
                url: String::new(),
                sha256: hash.into(),
            },
            resources: BTreeMap::new(),
        };
        install_package(root.path(), "first", &package, |file, target| {
            fs::write(target, b"abc")?;
            verify(file, target)
        })
        .unwrap();
        assert_eq!(
            fs::read_to_string(root.path().join("active")).unwrap(),
            "first"
        );
        assert!(
            install_package(root.path(), "second", &package, |file, target| {
                fs::write(target, b"wrong")?;
                verify(file, target)
            })
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(root.path().join("active")).unwrap(),
            "first"
        );
        assert!(!root.path().join("second").exists());
    }
}
