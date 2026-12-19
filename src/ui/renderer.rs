//! Which OpenGL renderer the window asks Mesa for.
//!
//! Without a GPU device, as in a dev container under WSL that is not given
//! `/dev/dxg`, Mesa looks for a hardware driver and then tries Zink before it
//! falls back to its software renderer, and prints a libEGL warning or error
//! at each step. Asking for the software renderer up front skips that search,
//! and the window looks the same.

use std::path::Path;

use crate::info;

const SOFTWARE: &str = "LIBGL_ALWAYS_SOFTWARE";

/// Asks Mesa for its software renderer when `/dev` has no GPU device and
/// `LIBGL_ALWAYS_SOFTWARE` is not already set, either way.
///
/// It changes the environment, so call it before any other thread starts.
pub fn choose() {
    if !cfg!(target_os = "linux")
        || std::env::var_os(SOFTWARE).is_some()
        || has_gpu_device(Path::new("/dev"))
    {
        return;
    }
    // SAFETY: called from `main` before any other thread exists, so nothing
    // reads the environment while it changes.
    unsafe { std::env::set_var(SOFTWARE, "1") };
    info!("no GPU device in /dev: drawing in software ({SOFTWARE}=0 tries the GPU anyway)");
}

/// Whether `dev` holds a device that a GPU driver can open: a DRM node, the
/// device WSL passes the Windows GPU through, or NVIDIA's own.
fn has_gpu_device(dev: &Path) -> bool {
    let drm_node = std::fs::read_dir(dev.join("dri")).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("renderD") || name.starts_with("card")
        })
    });
    drm_node || dev.join("dxg").exists() || dev.join("nvidia0").exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn dev(name: &str, files: &[&str]) -> PathBuf {
        let dev =
            std::env::temp_dir().join(format!("ruscal-test-dev-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dev);
        std::fs::create_dir_all(&dev).unwrap();
        for file in files {
            let path = dev.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        dev
    }

    #[test]
    fn no_gpu_device_in_a_bare_container() {
        let dev = dev("bare", &["null", "dri/by-path/placeholder"]);
        assert!(!has_gpu_device(&dev));
        std::fs::remove_dir_all(dev).unwrap();
    }

    #[test]
    fn a_drm_node_wsl_gpu_or_nvidia_device_is_a_gpu() {
        for (name, file) in [
            ("render", "dri/renderD128"),
            ("card", "dri/card0"),
            ("dxg", "dxg"),
            ("nvidia", "nvidia0"),
        ] {
            let dev = dev(name, &[file]);
            assert!(has_gpu_device(&dev), "{file}");
            std::fs::remove_dir_all(dev).unwrap();
        }
    }
}
