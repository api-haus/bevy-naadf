//! Raw `libloading` symbol table for `libInstaMATNativeInterface.so`.
//!
//! One `extern "C"` function-pointer field per C symbol we bind. Every
//! signature here is line-cited to `instamat/InstaMATWrapper/interface.py` —
//! the `argtypes` table at `interface.py:3355-3838` and the `restype` table at
//! `interface.py:3842-3941`. `ctypes.c_bool` is one byte on Linux x86-64, so
//! every success-flag return is bound as `u8` (the safe layer in `ffi/mod.rs`
//! turns it into a Rust `bool`).
//!
//! No safe logic lives here — `open()` just `dlopen`s the wrapper and copies
//! out the raw `fn` pointers. The owning [`libloading::Library`] is moved into
//! the struct last and kept alive for the symbols' whole lifetime.

use std::os::raw::{c_char, c_float, c_void};
use std::path::Path;

use libloading::{Library, Symbol};

use super::types::{GraphObject, OutputParameterDefinition};
use super::InstaMatError;

/// `ProgressCallback = ctypes.CFUNCTYPE(None, ctypes.c_float)` —
/// `interface.py:539`. A `void(float)` C callback. The Python layer always
/// constructs a real callback (`interface.py:2300-2305`), so we pass a no-op
/// function pointer, never null.
pub type ProgressCallback = unsafe extern "C" fn(c_float);

/// A no-op progress callback — passed to `ExecuteElementExecutionForKey`.
pub unsafe extern "C" fn noop_progress_callback(_progress: c_float) {}

/// The raw bound symbol table. Hand-written `extern "C"` aliases derived from
/// `interface.py` — there is no C header for the native interface, so this is
/// the binding target (the reuse audit confirms hand-written signatures are the
/// path; `bindgen` is not applicable).
#[allow(dead_code)]
pub struct RawInstaMat {
    /// Kept alive so the raw `fn` pointers below never outlive their library.
    _lib: Library,

    // ---- lifecycle ------------------------------------------------------
    /// `LoadLinkedLibrary` — argtypes `[c_char_p]` (`interface.py:3380`),
    /// restype `c_bool` (`:3871`). Argument is the InstaMAT Studio *install
    /// root directory* (`InstaMAT_Utilities.py:1272,1278`), not a `.so` path.
    pub load_linked_library: unsafe extern "C" fn(*const c_char) -> u8,
    /// `InitializeModules` — argtypes `[POINTER(c_bool)]` (`interface.py:3377`),
    /// restype `c_bool` (`:3856`). Writes `is_authorized` through the out-param.
    pub initialize_modules: unsafe extern "C" fn(*mut u8) -> u8,
    /// `InitializeBackend` — argtypes `[c_int32, c_bool]` (`interface.py:3365`),
    /// restype `c_bool` (`:3877`). Args: `BackendType`, `is_plugin_loading_enabled`.
    pub initialize_backend: unsafe extern "C" fn(i32, u8) -> u8,
    /// `IsInitialized` — restype `c_bool` (`interface.py:3875`).
    pub is_initialized: unsafe extern "C" fn() -> u8,
    /// `IsAuthorized` — restype `c_bool` (`interface.py:3855`).
    pub is_authorized: unsafe extern "C" fn() -> u8,
    /// `GetAuthorizationInformation` — restype `c_char_p` (`interface.py:3853`).
    /// The Python wrapper decodes the result without freeing it
    /// (`interface.py:800-806`), so the safe layer must NOT `FreeMemory` it.
    pub get_authorization_information: unsafe extern "C" fn() -> *const c_char,
    /// `GetSDKVersion` — restype `c_char_p` (`interface.py:3851`). Likewise not
    /// freed by the Python wrapper (`interface.py:768-774`).
    pub get_sdk_version: unsafe extern "C" fn() -> *const c_char,
    /// `Uninitialize` — restype `c_bool` (`interface.py:3876`).
    pub uninitialize: unsafe extern "C" fn() -> u8,

    // ---- package loading ------------------------------------------------
    /// `AllocPackageFromFile` — argtypes `[c_char_p]` (`interface.py:3419`),
    /// restype `c_bool` (`:3867`). Argument is the `.imp` file path.
    pub alloc_package_from_file: unsafe extern "C" fn(*const c_char) -> u8,
    /// `DeallocPackageFromFile` — argtypes `[c_char_p]` (`interface.py:3429`),
    /// restype `c_bool` (`:3868`).
    pub dealloc_package_from_file: unsafe extern "C" fn(*const c_char) -> u8,
    /// `LoadPackagesAtPath` — argtypes `[c_char_p, c_bool]`
    /// (`interface.py:3395`), restype `c_bool` (`:3865`).
    pub load_packages_at_path: unsafe extern "C" fn(*const c_char, u8) -> u8,

    // ---- enumeration ----------------------------------------------------
    /// `GetGraphObjectsForPackage` — argtypes
    /// `[c_char_p, POINTER(POINTER(GraphObject)), POINTER(c_uint32)]`
    /// (`interface.py:3422-3426`), restype `c_bool` (`:3882`). The `c_char_p`
    /// is the package *file path* (`interface.py:1148`); the SDK writes a
    /// heap-allocated `GraphObject` array + its element count through the
    /// out-params (both freed with `FreeMemory`).
    pub get_graph_objects_for_package:
        unsafe extern "C" fn(*const c_char, *mut *mut GraphObject, *mut u32) -> u8,

    // ---- per-material execution -----------------------------------------
    /// `AllocElementExecution` — argtypes `[c_char_p, c_char_p, c_char_p, c_int32]`
    /// (`interface.py:3573`), restype `c_bool` (`:3879`). Args: caller-chosen
    /// `execution_key`, package file path, graph id, `ExecutionFlags`.
    pub alloc_element_execution:
        unsafe extern "C" fn(*const c_char, *const c_char, *const c_char, i32) -> u8,
    /// `DeallocElementExecution` — argtypes `[c_char_p]` (`interface.py:3576`),
    /// restype `c_bool` (`:3880`).
    pub dealloc_element_execution: unsafe extern "C" fn(*const c_char) -> u8,
    /// `SetExecutionFormat` — argtypes `[c_char_p, c_uint32, c_uint32, c_int32]`
    /// (`interface.py:3579`), restype `c_bool` (`:3874`). Args: `execution_key`,
    /// width, height, `ExecutionFormat`.
    pub set_execution_format: unsafe extern "C" fn(*const c_char, u32, u32, i32) -> u8,
    /// `ExecuteElementExecutionForKey` — argtypes `[c_char_p, ProgressCallback]`
    /// (`interface.py:3756`), restype `c_bool` (`:3924`).
    pub execute_element_execution_for_key:
        unsafe extern "C" fn(*const c_char, ProgressCallback) -> u8,

    // ---- output enumeration + texture pull ------------------------------
    /// `GetOutputParameterDefinitionsForKey` — argtypes
    /// `[c_char_p, POINTER(POINTER(OutputParameterDefinition)), POINTER(c_uint32)]`
    /// (`interface.py:3746-3750`), restype `c_bool` (`:3926`). SDK writes a
    /// heap-allocated `OutputParameterDefinition` array + count through the
    /// out-params (freed with `FreeMemory`).
    pub get_output_parameter_definitions_for_key:
        unsafe extern "C" fn(*const c_char, *mut *mut OutputParameterDefinition, *mut u32) -> u8,
    /// `GetOutputImageCount` — argtypes `[c_char_p, POINTER(c_uint32)]`
    /// (`interface.py:3762`), restype `c_bool` (`:3928`).
    pub get_output_image_count: unsafe extern "C" fn(*const c_char, *mut u32) -> u8,
    /// `GetColorSpaceForOutputParameter` — argtypes
    /// `[c_char_p, c_uint32, POINTER(c_uint32)]` (`interface.py:3774`),
    /// restype `c_bool` (`:3930`).
    pub get_color_space_for_output_parameter:
        unsafe extern "C" fn(*const c_char, u32, *mut u32) -> u8,
    /// `GetTextureDataForOutputParameter` — argtypes
    /// `[c_char_p, c_uint32, POINTER(c_ubyte), c_uint64, c_int32]`
    /// (`interface.py:3765-3771`), restype `c_bool` (`:3929`). Args:
    /// `execution_key`, parameter index, caller-allocated byte buffer, buffer
    /// size, `Rotation`.
    pub get_texture_data_for_output_parameter:
        unsafe extern "C" fn(*const c_char, u32, *mut u8, u64, i32) -> u8,

    // ---- SDK memory ------------------------------------------------------
    /// `FreeMemory` — argtypes `[c_void_p]` (`interface.py:3817`). Releases the
    /// heap-allocated strings and out-param arrays the SDK hands back.
    pub free_memory: unsafe extern "C" fn(*mut c_void),
}

impl RawInstaMat {
    /// `dlopen`s the native-interface wrapper at `wrapper_so_path` and binds
    /// every symbol from the table above.
    ///
    /// # Safety
    /// Loading an arbitrary shared library and calling through raw `fn`
    /// pointers is inherently unsafe; the caller (the `ffi/mod.rs` safe layer)
    /// guarantees the path points at a genuine `libInstaMATNativeInterface.so`.
    pub fn open(wrapper_so_path: &Path) -> Result<Self, InstaMatError> {
        // SAFETY: `Library::new` runs the library's initializers; the path is a
        // user-provided InstaMAT install artifact.
        let lib = unsafe {
            Library::new(wrapper_so_path)
                .map_err(|_| InstaMatError::LibraryNotFound(wrapper_so_path.to_path_buf()))?
        };

        // Resolve one symbol, copying out the raw `fn` pointer. `*s`
        // dereferences the `Symbol` to the bare pointer; legal because `lib` is
        // moved into the returned struct below, so the pointer never outlives
        // its library. `$name` is the plain C symbol name as a `&str`; the
        // macro appends the NUL terminator `libloading::Library::get` needs.
        macro_rules! sym {
            ($name:literal) => {{
                // SAFETY: the symbol name matches an exported function in the
                // wrapper .so (verified against its symbol table); the bound
                // signature matches `interface.py`.
                let s: Symbol<_> = unsafe {
                    lib.get(concat!($name, "\0").as_bytes())
                        .map_err(|_| InstaMatError::SymbolMissing($name))?
                };
                *s
            }};
        }

        let raw = RawInstaMat {
            load_linked_library: sym!("LoadLinkedLibrary"),
            initialize_modules: sym!("InitializeModules"),
            initialize_backend: sym!("InitializeBackend"),
            is_initialized: sym!("IsInitialized"),
            is_authorized: sym!("IsAuthorized"),
            get_authorization_information: sym!("GetAuthorizationInformation"),
            get_sdk_version: sym!("GetSDKVersion"),
            uninitialize: sym!("Uninitialize"),
            alloc_package_from_file: sym!("AllocPackageFromFile"),
            dealloc_package_from_file: sym!("DeallocPackageFromFile"),
            load_packages_at_path: sym!("LoadPackagesAtPath"),
            get_graph_objects_for_package: sym!("GetGraphObjectsForPackage"),
            alloc_element_execution: sym!("AllocElementExecution"),
            dealloc_element_execution: sym!("DeallocElementExecution"),
            set_execution_format: sym!("SetExecutionFormat"),
            execute_element_execution_for_key: sym!("ExecuteElementExecutionForKey"),
            get_output_parameter_definitions_for_key: sym!("GetOutputParameterDefinitionsForKey"),
            get_output_image_count: sym!("GetOutputImageCount"),
            get_color_space_for_output_parameter: sym!("GetColorSpaceForOutputParameter"),
            get_texture_data_for_output_parameter: sym!("GetTextureDataForOutputParameter"),
            free_memory: sym!("FreeMemory"),
            // Move the library in last — all `get` calls above borrowed it.
            _lib: lib,
        };

        Ok(raw)
    }
}
