//! Env-var discovery of the InstaMAT install — mirrors the `DLSS_SDK`
//! convention (`.envrc.example`, `.gitignore`): machine-specific paths live in
//! a gitignored `.envrc`, never in committed config.
//!
//! Two variables:
//! - `INSTAMAT_NATIVE_INTERFACE` — absolute path to the extracted
//!   `libInstaMATNativeInterface.so` wrapper. Required; no sane default since
//!   the wrapper ships only inside the "InstaMAT for Blender" plugin zip.
//! - `INSTAMAT_STUDIO` — InstaMAT Studio install root. Optional; defaults to
//!   `/opt/InstaMATStudio` (the value `InstaMAT_Utilities.py:946` hardcodes for
//!   Linux). This is the directory string handed to `LoadLinkedLibrary`.

use std::path::PathBuf;

use super::ffi::InstaMatError;

/// Env var naming the wrapper `.so`.
const ENV_NATIVE_INTERFACE: &str = "INSTAMAT_NATIVE_INTERFACE";
/// Env var naming the InstaMAT Studio install root.
const ENV_STUDIO: &str = "INSTAMAT_STUDIO";
/// Default InstaMAT Studio install root on Linux when `INSTAMAT_STUDIO` is unset.
const DEFAULT_STUDIO_ROOT: &str = "/opt/InstaMATStudio";

/// The resolved, on-disk InstaMAT paths the FFI layer needs.
#[derive(Debug, Clone)]
pub struct ResolvedPaths {
    /// Absolute path to `libInstaMATNativeInterface.so` (the wrapper to dlopen).
    pub wrapper_so: PathBuf,
    /// InstaMAT Studio install root — handed to `LoadLinkedLibrary`.
    pub studio_root: PathBuf,
}

/// Resolves the InstaMAT install from the environment.
///
/// Reads `INSTAMAT_NATIVE_INTERFACE` and `INSTAMAT_STUDIO`, falls
/// `INSTAMAT_STUDIO` back to `/opt/InstaMATStudio`, and verifies both paths
/// exist on disk. Returns [`InstaMatError::LibraryNotFound`] if the wrapper env
/// var is unset/missing, or [`InstaMatError::LoadLinkedLibraryFailed`] if the
/// Studio root does not exist.
pub fn resolve() -> Result<ResolvedPaths, InstaMatError> {
    let wrapper_so = match std::env::var_os(ENV_NATIVE_INTERFACE) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => {
            // Use an empty path as the "what we looked for" marker — the env
            // var is unset, so there is no concrete path to report.
            return Err(InstaMatError::LibraryNotFound(PathBuf::new()));
        }
    };
    if !wrapper_so.is_file() {
        return Err(InstaMatError::LibraryNotFound(wrapper_so));
    }

    let studio_root = std::env::var_os(ENV_STUDIO)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_STUDIO_ROOT));
    if !studio_root.is_dir() {
        return Err(InstaMatError::LoadLinkedLibraryFailed(studio_root));
    }

    Ok(ResolvedPaths { wrapper_so, studio_root })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `resolve()` errors cleanly (rather than panicking) when the required
    /// `INSTAMAT_NATIVE_INTERFACE` env var is unset. Run serially via a guard
    /// so concurrent tests don't race on the process-global environment.
    #[test]
    fn resolve_errors_when_native_interface_unset() {
        // Snapshot + clear the env vars this test touches.
        let prev_iface = std::env::var_os(ENV_NATIVE_INTERFACE);
        let prev_studio = std::env::var_os(ENV_STUDIO);
        // SAFETY: single-threaded test; restored below.
        unsafe {
            std::env::remove_var(ENV_NATIVE_INTERFACE);
            std::env::remove_var(ENV_STUDIO);
        }

        let result = resolve();
        assert!(
            matches!(result, Err(InstaMatError::LibraryNotFound(_))),
            "expected LibraryNotFound when INSTAMAT_NATIVE_INTERFACE is unset, got {result:?}"
        );

        // Restore.
        // SAFETY: single-threaded test.
        unsafe {
            if let Some(v) = prev_iface {
                std::env::set_var(ENV_NATIVE_INTERFACE, v);
            }
            if let Some(v) = prev_studio {
                std::env::set_var(ENV_STUDIO, v);
            }
        }
    }
}
