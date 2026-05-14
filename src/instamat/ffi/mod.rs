//! FFI layer for the InstaMAT native runtime.
//!
//! - [`types`] — `#[repr(C)]` structs + integer enums mirroring `interface.py`.
//! - [`sys`] — the raw `libloading` symbol table ([`sys::RawInstaMat`]).
//! - this module — the safe RAII wrapper ([`InstaMat`], [`Package`],
//!   [`Execution`]) over [`sys::RawInstaMat`], plus the [`InstaMatError`] type.
//!
//! The lifecycle is the one the InstaMAT Blender plugin follows
//! (`InstaMAT_Utilities.py:1278-1326`): `dlopen` the wrapper → `LoadLinkedLibrary`
//! with the Studio install root → `InitializeModules` (check `is_authorized`)
//! → `InitializeBackend`. RAII `Drop` impls call the matching dealloc /
//! `Uninitialize` so cleanup order is correct (inner scopes drop first).

mod sys;
pub mod types;

use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};

use sys::{noop_progress_callback, RawInstaMat};
use types::{
    variable_type, BackendType, ColorSpace, ExecutionFlags, ExecutionFormat, GraphObject,
    OutputParameterDefinition, PixelType, Rotation,
};

use super::discovery::ResolvedPaths;

/// Everything that can go wrong driving the InstaMAT native runtime.
#[derive(Debug)]
pub enum InstaMatError {
    /// The wrapper `.so` could not be `dlopen`ed at the resolved path.
    LibraryNotFound(PathBuf),
    /// A required C symbol was absent from the wrapper `.so`.
    SymbolMissing(&'static str),
    /// `LoadLinkedLibrary` returned `false` for the given Studio install root.
    LoadLinkedLibraryFailed(PathBuf),
    /// `InitializeModules` reported the machine is not licensed/authorized.
    /// This is the Q4 hard stop — never silently downgraded past.
    Unauthorized {
        /// The `GetAuthorizationInformation` string, for the operator's log.
        info: String,
    },
    /// `InitializeModules` returned `false` but the machine *was* authorized.
    InitializeModulesFailed,
    /// Neither the GPU nor the CPU backend could be initialized.
    InitializeBackendFailed,
    /// `AllocPackageFromFile` failed for the given `.imp`.
    PackageLoadFailed(PathBuf),
    /// The package contained no graph objects to bake.
    NoGraphObjects,
    /// An element execution (alloc / set-format / execute) failed.
    ExecutionFailed(String),
    /// Pulling raw texture bytes for an output parameter failed.
    TextureFetchFailed {
        /// The output parameter name that failed.
        output: String,
    },
    /// A path or graph string contained an interior NUL byte.
    InvalidCString(String),
}

impl std::fmt::Display for InstaMatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LibraryNotFound(p) => {
                write!(f, "libInstaMATNativeInterface.so could not be loaded from {p:?}")
            }
            Self::SymbolMissing(s) => {
                write!(f, "required InstaMAT C symbol `{s}` is missing from the wrapper library")
            }
            Self::LoadLinkedLibraryFailed(p) => write!(
                f,
                "LoadLinkedLibrary failed for InstaMAT Studio install root {p:?} \
                 (is lib/libInstaMAT.so present?)"
            ),
            Self::Unauthorized { info } => write!(
                f,
                "InstaMAT is unauthorized — InitializeModules returned is_authorized = false; \
                 authorization info: {info}"
            ),
            Self::InitializeModulesFailed => write!(f, "InstaMAT InitializeModules failed"),
            Self::InitializeBackendFailed => {
                write!(f, "InstaMAT InitializeBackend failed for both GPU and CPU backends")
            }
            Self::PackageLoadFailed(p) => write!(f, "AllocPackageFromFile failed for {p:?}"),
            Self::NoGraphObjects => {
                write!(f, "the InstaMAT package contained no graph objects to bake")
            }
            Self::ExecutionFailed(s) => write!(f, "InstaMAT element execution failed: {s}"),
            Self::TextureFetchFailed { output } => {
                write!(f, "could not fetch texture data for output parameter `{output}`")
            }
            Self::InvalidCString(s) => {
                write!(f, "string contained an interior NUL byte and cannot cross the C ABI: {s}")
            }
        }
    }
}

impl std::error::Error for InstaMatError {}

/// Builds a `CString` from a path / string, mapping interior-NUL failures into
/// [`InstaMatError::InvalidCString`].
fn cstring(s: &str) -> Result<CString, InstaMatError> {
    CString::new(s).map_err(|_| InstaMatError::InvalidCString(s.to_owned()))
}

/// Copies an SDK-returned, *non-owned* `*const c_char` into an owned `String`.
/// Used for `GetAuthorizationInformation` / `GetSDKVersion`, which the Python
/// wrapper decodes without `FreeMemory` (`interface.py:800-806`, `:768-774`).
///
/// # Safety
/// `ptr` must be either null or a valid NUL-terminated C string owned by the SDK.
unsafe fn borrowed_cstr_to_string(ptr: *const std::os::raw::c_char) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        // SAFETY: caller guarantees `ptr` is a valid NUL-terminated string.
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
    }
}

/// The InstaMAT native runtime. RAII: [`Drop`] calls `Uninitialize`.
///
/// Construct with [`InstaMat::initialize`]. There is exactly one logical
/// instance per process — the SDK is single-instance and not thread-safe, but
/// the `instamat_bake` tool is a single-threaded CLI doing one bake per process,
/// so no `Mutex` or other synchronization is needed.
pub struct InstaMat {
    raw: RawInstaMat,
}

impl InstaMat {
    /// Runs the full InstaMAT bring-up lifecycle and returns a live runtime
    /// handle. Mirrors `InstaMAT_Utilities.py:1278-1326`.
    ///
    /// # Errors
    /// - [`InstaMatError::Unauthorized`] when `InitializeModules` reports the
    ///   machine is not licensed. This is the Q4 hard stop — the caller must
    ///   surface it and stop, never fabricate a fallback.
    /// - other [`InstaMatError`] variants for each lifecycle step that fails.
    pub fn initialize(paths: &ResolvedPaths) -> Result<Self, InstaMatError> {
        // 1. dlopen the native-interface wrapper.
        let raw = RawInstaMat::open(&paths.wrapper_so)?;

        // 2. LoadLinkedLibrary with the Studio *install-root directory* — the
        //    wrapper resolves lib/libInstaMAT.so internally
        //    (InstaMAT_Utilities.py:1272,1278 → interface.py:683).
        let studio_root = paths
            .studio_root
            .to_str()
            .ok_or_else(|| InstaMatError::InvalidCString(paths.studio_root.display().to_string()))?;
        let studio_c = cstring(studio_root)?;
        // SAFETY: `studio_c` outlives the call; the wrapper copies the string.
        let load_ok = unsafe { (raw.load_linked_library)(studio_c.as_ptr()) };
        if load_ok == 0 {
            return Err(InstaMatError::LoadLinkedLibraryFailed(paths.studio_root.clone()));
        }

        // 3. InitializeModules → is_authorized out-param. The unauthorized path
        //    is the Q4 hard stop.
        let mut authorized: u8 = 0;
        // SAFETY: `authorized` is a valid u8 out-param.
        let init_ok = unsafe { (raw.initialize_modules)(&mut authorized) };
        if authorized == 0 {
            // SAFETY: GetAuthorizationInformation returns a non-owned C string.
            let info = unsafe { borrowed_cstr_to_string((raw.get_authorization_information)()) };
            return Err(InstaMatError::Unauthorized { info });
        }
        if init_ok == 0 {
            return Err(InstaMatError::InitializeModulesFailed);
        }

        // 4. InitializeBackend — try GPU first, fall back to CPU (a headless
        //    processor host may lack a usable GPU context). `is_plugin_loading`
        //    is false, matching the Blender plugin (InstaMAT_Utilities.py:1319).
        // SAFETY: plain scalar args.
        let gpu_ok = unsafe { (raw.initialize_backend)(BackendType::Gpu as i32, 0) };
        if gpu_ok == 0 {
            // SAFETY: plain scalar args.
            let cpu_ok = unsafe { (raw.initialize_backend)(BackendType::Cpu as i32, 0) };
            if cpu_ok == 0 {
                return Err(InstaMatError::InitializeBackendFailed);
            }
        }

        let insta = InstaMat { raw };

        // 5. Load the InstaMAT Studio *system library* (the bundled atoms /
        //    sub-graphs in <studio_root>/Environment/Library.IMP). User
        //    packages such as `Steampunk metal.IMP` reference these by graph id;
        //    without the system library loaded `AllocElementExecution` fails
        //    with "Missing dependencies in package". The Blender plugin does
        //    the same via `load_environment()` →
        //    `LoadPackagesAtPath(EnvironmentPath, is_system_library=true)`
        //    (`InstaMAT_Utilities.py:1447-1460,1498`). Best-effort: a `false`
        //    return is logged by the SDK but not fatal here — a self-contained
        //    `.imp` with no dependencies would still bake.
        insta.load_system_library(&paths.studio_root);

        Ok(insta)
    }

    /// The SDK version string (`GetSDKVersion`). Best-effort; empty on failure.
    pub fn sdk_version(&self) -> String {
        // SAFETY: GetSDKVersion returns a non-owned C string or null.
        unsafe { borrowed_cstr_to_string((self.raw.get_sdk_version)()) }
    }

    /// Loads the InstaMAT Studio system library from `studio_root` via
    /// `LoadPackagesAtPath(path, is_system_library = true)` so packages that
    /// reference bundled atoms / sub-graphs can resolve their dependencies.
    /// Best-effort — returns the SDK's success flag but the caller treats a
    /// `false` as non-fatal (mirrors `InstaMAT_Utilities.py:1498`).
    fn load_system_library(&self, studio_root: &Path) -> bool {
        let Some(root_str) = studio_root.to_str() else {
            return false;
        };
        let Ok(root_c) = cstring(root_str) else {
            return false;
        };
        // SAFETY: `root_c` outlives the call; `1` is `is_system_library = true`.
        unsafe { (self.raw.load_packages_at_path)(root_c.as_ptr(), 1) != 0 }
    }

    /// Loads a `.imp` package from disk via `AllocPackageFromFile`, returning a
    /// RAII [`Package`] handle (its `Drop` calls `DeallocPackageFromFile`).
    pub fn load_package(&self, imp_path: &Path) -> Result<Package<'_>, InstaMatError> {
        let path_str = imp_path
            .to_str()
            .ok_or_else(|| InstaMatError::InvalidCString(imp_path.display().to_string()))?;
        let file_cstr = cstring(path_str)?;
        // SAFETY: `file_cstr` outlives the call.
        let ok = unsafe { (self.raw.alloc_package_from_file)(file_cstr.as_ptr()) };
        if ok == 0 {
            return Err(InstaMatError::PackageLoadFailed(imp_path.to_path_buf()));
        }
        Ok(Package { mat: self, file_cstr })
    }
}

impl Drop for InstaMat {
    fn drop(&mut self) {
        // SAFETY: no other InstaMAT call is in flight (the bake tool is
        // single-threaded, one bake per process); Uninitialize is the documented
        // shutdown call (step 7 of the native-interface sequence).
        unsafe {
            (self.raw.uninitialize)();
        }
    }
}

/// A loaded `.imp` package. RAII: [`Drop`] calls `DeallocPackageFromFile`.
pub struct Package<'a> {
    mat: &'a InstaMat,
    /// The `.imp` file path as a `CString` — `AllocPackageFromFile`,
    /// `DeallocPackageFromFile`, `AllocElementExecution` and
    /// `GetGraphObjectsForPackage` all key the package by this same path string
    /// (`interface.py:984,998,1148,2184`).
    file_cstr: CString,
}

impl Package<'_> {
    /// Enumerates the graph objects (materials) in this package via
    /// `GetGraphObjectsForPackage`. Each returned [`GraphInfo`] owns copies of
    /// the SDK strings; the SDK-side array and its element strings are released
    /// with `FreeMemory` before this returns (mirroring `interface.py:1159-1173`).
    pub fn graph_objects(&self) -> Result<Vec<GraphInfo>, InstaMatError> {
        let mut array: *mut GraphObject = std::ptr::null_mut();
        let mut count: u32 = 0;
        // SAFETY: `array` / `count` are valid out-params; `file_cstr` outlives
        // the call.
        let ok = unsafe {
            (self.mat.raw.get_graph_objects_for_package)(
                self.file_cstr.as_ptr(),
                &mut array,
                &mut count,
            )
        };
        if ok == 0 || array.is_null() {
            return Err(InstaMatError::NoGraphObjects);
        }

        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            // SAFETY: `array` points to `count` contiguous `GraphObject`s; the
            // struct is `#[repr(C, packed)]` so the stride matches the SDK.
            let go = unsafe { *array.add(i) };
            // Copy the packed pointer fields into locals before reading through
            // them (no references into a packed struct).
            let name_ptr = go.name;
            let id_ptr = go.id;
            let name = unsafe { borrowed_cstr_to_string(name_ptr) };
            let id = unsafe { borrowed_cstr_to_string(id_ptr) };
            // Free the SDK-owned element strings (interface.py:1161-1167).
            if !name_ptr.is_null() {
                unsafe { (self.mat.raw.free_memory)(name_ptr as *mut _) };
            }
            if !id_ptr.is_null() {
                unsafe { (self.mat.raw.free_memory)(id_ptr as *mut _) };
            }
            out.push(GraphInfo {
                name,
                id,
                supports_grayscale_permutation: go.supports_grayscale_permutation != 0,
            });
        }
        // Free the SDK-owned array (interface.py:1173).
        // SAFETY: `array` was allocated by the SDK and is freed exactly once.
        unsafe { (self.mat.raw.free_memory)(array as *mut _) };

        if out.is_empty() {
            return Err(InstaMatError::NoGraphObjects);
        }
        Ok(out)
    }

    /// Allocates an element execution for one graph object via
    /// `AllocElementExecution`, returning a RAII [`Execution`] handle (its
    /// `Drop` calls `DeallocElementExecution`). `execution_key` is a
    /// caller-chosen string handle the SDK keys the instance by.
    pub fn alloc_execution<'p>(
        &'p self,
        execution_key: &str,
        graph_id: &str,
    ) -> Result<Execution<'p>, InstaMatError> {
        let key = cstring(execution_key)?;
        let graph_c = cstring(graph_id)?;
        // SAFETY: all three CStrings outlive the call.
        let ok = unsafe {
            (self.mat.raw.alloc_element_execution)(
                key.as_ptr(),
                self.file_cstr.as_ptr(),
                graph_c.as_ptr(),
                ExecutionFlags::None as i32,
            )
        };
        if ok == 0 {
            return Err(InstaMatError::ExecutionFailed(format!(
                "AllocElementExecution failed for graph `{graph_id}`"
            )));
        }
        Ok(Execution { mat: self.mat, key })
    }
}

impl Drop for Package<'_> {
    fn drop(&mut self) {
        // SAFETY: the package was successfully allocated; dealloc once.
        unsafe {
            (self.mat.raw.dealloc_package_from_file)(self.file_cstr.as_ptr());
        }
    }
}

/// One graph object (material) inside a package — owned copies of the SDK data.
#[derive(Debug, Clone)]
pub struct GraphInfo {
    /// Human-readable graph name.
    pub name: String,
    /// The graph id — addresses this graph in `AllocElementExecution`.
    pub id: String,
    /// Whether the graph supports a grayscale permutation.
    pub supports_grayscale_permutation: bool,
}

/// A live element execution. RAII: [`Drop`] calls `DeallocElementExecution`.
pub struct Execution<'a> {
    mat: &'a InstaMat,
    /// The caller-chosen execution key.
    key: CString,
}

/// One image output parameter discovered after an execution — owned copies of
/// the SDK [`OutputParameterDefinition`] fields.
#[derive(Debug, Clone)]
pub struct OutputInfo {
    /// The output parameter name (matched case-insensitively to PBR channels).
    pub name: String,
    /// The parameter index — passed to `GetTextureDataForOutputParameter`.
    pub index: u32,
    /// Exact byte count of the texture buffer the SDK will fill.
    pub size: u64,
    /// `VariableType` discriminant — used to keep only image outputs.
    pub output_type: u32,
    /// The pixel layout of the output buffer.
    pub pixel_type: Option<PixelType>,
    /// The color space the SDK reports for this output.
    pub color_space: Option<ColorSpace>,
}

impl Execution<'_> {
    /// Sets the output resolution + pixel format via `SetExecutionFormat`.
    pub fn set_format(
        &self,
        width: u32,
        height: u32,
        format: ExecutionFormat,
    ) -> Result<(), InstaMatError> {
        // SAFETY: `key` outlives the call; the rest are plain scalars.
        let ok = unsafe {
            (self.mat.raw.set_execution_format)(
                self.key.as_ptr(),
                width,
                height,
                format as i32,
            )
        };
        if ok == 0 {
            return Err(InstaMatError::ExecutionFailed("SetExecutionFormat failed".into()));
        }
        Ok(())
    }

    /// Runs the execution via `ExecuteElementExecutionForKey`, passing a no-op
    /// progress callback (the Python layer always passes a real callback —
    /// `interface.py:2300-2305` — never null).
    pub fn execute(&self) -> Result<(), InstaMatError> {
        // SAFETY: `key` outlives the call; `noop_progress_callback` is a valid
        // `extern "C"` fn pointer.
        let ok = unsafe {
            (self.mat.raw.execute_element_execution_for_key)(
                self.key.as_ptr(),
                noop_progress_callback,
            )
        };
        if ok == 0 {
            return Err(InstaMatError::ExecutionFailed(
                "ExecuteElementExecutionForKey failed".into(),
            ));
        }
        Ok(())
    }

    /// Enumerates the output parameter definitions via
    /// `GetOutputParameterDefinitionsForKey`, returning only image outputs
    /// (`ElementImage` / `ElementImageGray` — the Blender plugin likewise skips
    /// `ElementMesh` / `ElementScene`, `InstaMAT_Utilities.py:2893-2896`). The
    /// SDK-owned array + its element strings are freed with `FreeMemory` before
    /// this returns (mirroring `interface.py:2367-2385`).
    pub fn image_outputs(&self) -> Result<Vec<OutputInfo>, InstaMatError> {
        let mut array: *mut OutputParameterDefinition = std::ptr::null_mut();
        let mut count: u32 = 0;
        // SAFETY: valid out-params; `key` outlives the call.
        let ok = unsafe {
            (self.mat.raw.get_output_parameter_definitions_for_key)(
                self.key.as_ptr(),
                &mut array,
                &mut count,
            )
        };
        if ok == 0 || array.is_null() {
            return Err(InstaMatError::ExecutionFailed(
                "GetOutputParameterDefinitionsForKey failed".into(),
            ));
        }

        let mut out = Vec::new();
        for i in 0..count as usize {
            // SAFETY: `array` points to `count` contiguous, `#[repr(C, packed)]`
            // `OutputParameterDefinition`s — stride matches the SDK.
            let def = unsafe { *array.add(i) };
            // Copy packed fields into locals before use.
            let name_ptr = def.name;
            let id_ptr = def.id;
            let size = def.size;
            let index = def.index;
            let output_type = def.output_type;
            let pixel_type_raw = def.pixel_type;
            let color_space_raw = def.color_space_type;

            let name = unsafe { borrowed_cstr_to_string(name_ptr) };
            // Free the SDK-owned element strings (interface.py:2369-2375).
            if !name_ptr.is_null() {
                unsafe { (self.mat.raw.free_memory)(name_ptr as *mut _) };
            }
            if !id_ptr.is_null() {
                unsafe { (self.mat.raw.free_memory)(id_ptr as *mut _) };
            }

            if variable_type::is_image(output_type) {
                out.push(OutputInfo {
                    name,
                    index,
                    size,
                    output_type,
                    pixel_type: PixelType::from_raw(pixel_type_raw),
                    color_space: ColorSpace::from_raw(color_space_raw),
                });
            }
        }
        // Free the SDK-owned array (interface.py:2385).
        // SAFETY: `array` was SDK-allocated and is freed exactly once.
        unsafe { (self.mat.raw.free_memory)(array as *mut _) };

        Ok(out)
    }

    /// Pulls the raw texture bytes for one output parameter via
    /// `GetTextureDataForOutputParameter`. `index` is the
    /// `OutputParameterDefinition.index`; `size` its `.size` byte count
    /// (`interface.py:2444-2460` allocates a buffer of exactly `size_in_bytes`).
    pub fn texture_bytes(
        &self,
        output_name: &str,
        index: u32,
        size: u64,
    ) -> Result<Vec<u8>, InstaMatError> {
        let mut buffer = vec![0u8; size as usize];
        // SAFETY: `buffer` is `size` bytes; `key` outlives the call; rotation
        // matches the execution rotation (Degrees0 — we never rotate).
        let ok = unsafe {
            (self.mat.raw.get_texture_data_for_output_parameter)(
                self.key.as_ptr(),
                index,
                buffer.as_mut_ptr(),
                size,
                Rotation::Degrees0 as i32,
            )
        };
        if ok == 0 {
            return Err(InstaMatError::TextureFetchFailed { output: output_name.to_owned() });
        }
        Ok(buffer)
    }
}

impl Drop for Execution<'_> {
    fn drop(&mut self) {
        // SAFETY: the execution was successfully allocated; dealloc once.
        unsafe {
            (self.mat.raw.dealloc_element_execution)(self.key.as_ptr());
        }
    }
}
