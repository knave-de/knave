//! Graphics environment for the owned processes on a direct session.

use knave_desktop_api::{AUTO_EGL_VENDOR, AUTO_MESA_BO_REUSE, EGL_VENDOR_FILENAMES, MESA_BO_REUSE};
use std::{
    env, fs,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};

pub(super) struct Route {
    device: PathBuf,
    vendor: Option<PathBuf>,
    disable_bo_reuse: bool,
}

impl Route {
    pub(super) fn detect(device: PathBuf) -> Option<Self> {
        let explicit_vendor = [
            EGL_VENDOR_FILENAMES,
            "__EGL_VENDOR_LIBRARY_DIRS",
            "DRI_PRIME",
            "__NV_PRIME_RENDER_OFFLOAD",
            "__NV_PRIME_RENDER_OFFLOAD_PROVIDER",
            "__GLX_VENDOR_LIBRARY_NAME",
            "WGPU_ADAPTER_NAME",
            "WGPU_BACKEND",
            "WGPU_POWER_PREF",
            "VK_DRIVER_FILES",
            "VK_ICD_FILENAMES",
            "VK_LOADER_DRIVERS_SELECT",
            "MESA_VK_DEVICE_SELECT",
        ]
        .into_iter()
        .any(|name| env::var_os(name).is_some());
        let metadata = fs::metadata(&device).ok()?;
        if !metadata.file_type().is_char_device() {
            return None;
        }
        let number = metadata.rdev();
        let driver = fs::read_link(format!(
            "/sys/dev/char/{}:{}/device/driver",
            libc::major(number),
            libc::minor(number)
        ))
        .ok()?;
        let driver = driver.file_name()?.to_str()?;
        let disable_bo_reuse =
            matches!(driver, "i915" | "xe") && env::var_os(MESA_BO_REUSE).is_none();
        let vendor = (!explicit_vendor
            && matches!(driver, "i915" | "xe" | "amdgpu" | "radeon" | "nouveau"))
        .then(|| {
            mesa_on_hybrid([
                Path::new("/etc/glvnd/egl_vendor.d"),
                Path::new("/usr/share/glvnd/egl_vendor.d"),
            ])
        })
        .flatten();
        (disable_bo_reuse || vendor.is_some()).then_some(Self {
            device,
            vendor,
            disable_bo_reuse,
        })
    }

    pub(super) fn compositor(&self, command: &mut Command) {
        // Pin the node that supplied the driver policy.
        command.env("VILLAIN_DRM_DEVICE", &self.device);
        self.shell(command);
    }

    pub(super) fn shell(&self, command: &mut Command) {
        if let Some(vendor) = &self.vendor {
            command
                .env(EGL_VENDOR_FILENAMES, vendor)
                .env(AUTO_EGL_VENDOR, "1");
        }
        if self.disable_bo_reuse {
            // Iris can keep deleted render targets, such as a hidden surface's
            // swapchain, resident until later BO activity.
            command.env(MESA_BO_REUSE, "0").env(AUTO_MESA_BO_REUSE, "1");
        }
    }
}

fn mesa_on_hybrid<'a>(directories: impl IntoIterator<Item = &'a Path>) -> Option<PathBuf> {
    let mut mesa = None;
    let mut nvidia = false;
    for directory in directories {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let manifest: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
            let library = Path::new(manifest["ICD"]["library_path"].as_str()?)
                .file_name()?
                .to_str()?;
            match library {
                "libEGL_mesa.so.0" if mesa.is_none() => mesa = Some(path),
                "libEGL_mesa.so.0" => {}
                "libEGL_nvidia.so.0" => nvidia = true,
                // Keep normal discovery for unknown vendor combinations.
                _ => return None,
            }
        }
    }
    if nvidia { mesa } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_reuse_policy_applies_to_owned_graphics_processes() {
        let route = Route {
            device: PathBuf::from("/dev/dri/card0"),
            vendor: None,
            disable_bo_reuse: true,
        };
        let mut compositor = Command::new("knave");
        let mut shell = Command::new("knave");
        route.compositor(&mut compositor);
        route.shell(&mut shell);
        for command in [&compositor, &shell] {
            let settings: std::collections::BTreeMap<_, _> = command.get_envs().collect();
            assert_eq!(
                settings[std::ffi::OsStr::new(MESA_BO_REUSE)],
                Some(std::ffi::OsStr::new("0"))
            );
            assert_eq!(
                settings[std::ffi::OsStr::new(AUTO_MESA_BO_REUSE)],
                Some(std::ffi::OsStr::new("1"))
            );
        }
    }

    #[test]
    fn limits_discovery_only_for_recognized_hybrid_vendor_manifests() {
        let directory = tempfile::tempdir().unwrap();
        let manifest = |file: &str, library: &str| {
            let path = directory.path().join(file);
            fs::write(
                &path,
                serde_json::json!({"ICD": {"library_path": library}}).to_string(),
            )
            .unwrap();
            path
        };
        let mesa = manifest("84-any-mesa-name.json", "/usr/lib/libEGL_mesa.so.0");
        assert_eq!(mesa_on_hybrid([directory.path()]), None);
        manifest("nvidia.json", "libEGL_nvidia.so.0");
        assert_eq!(mesa_on_hybrid([directory.path()]), Some(mesa));
        manifest("other.json", "libEGL_other.so");
        assert_eq!(mesa_on_hybrid([directory.path()]), None);
    }
}
