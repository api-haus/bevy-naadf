//! `#[repr(C)]` structs and integer enums mirroring the InstaMAT native
//! interface, derived verbatim from `instamat/InstaMATWrapper/interface.py`
//! (the authoritative C-ABI surface bundled in the "InstaMAT for Blender" zip).
//!
//! Both `ctypes.Structure` definitions below are declared `_pack_ = 1` in
//! `interface.py` (`GraphObject` :196, `OutputParameterDefinition` :258), and
//! the SDK returns *arrays* of them through out-params — so the Rust mirrors
//! must use `#[repr(C, packed)]` to match the SDK's element stride exactly.
//! Read packed fields only through local copies (never take a reference into a
//! packed struct) to avoid unaligned-access UB.

use std::os::raw::c_char;

/// Mirrors `class GraphObject(ctypes.Structure)` — `interface.py:190-197`.
/// `_pack_ = 1`: field offsets are `Name=0`, `ID=8`,
/// `SupportsGrayscalePermutation=16`, total size 17.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct GraphObject {
    /// `Name` — heap-allocated by the SDK; release with `FreeMemory`.
    pub name: *const c_char,
    /// `ID` — heap-allocated by the SDK; release with `FreeMemory`.
    pub id: *const c_char,
    /// `SupportsGrayscalePermutation` (`ctypes.c_bool` — one byte on Linux x86-64).
    pub supports_grayscale_permutation: u8,
}

/// Mirrors `class OutputParameterDefinition(ctypes.Structure)` —
/// `interface.py:252-267`. `_pack_ = 1`; the `_fields_` order is
/// `Name, ID, Size, Index, OutputType, Type, ColorSpaceType`.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct OutputParameterDefinition {
    /// `Name` — heap-allocated by the SDK; release with `FreeMemory`.
    pub name: *const c_char,
    /// `ID` — heap-allocated by the SDK; release with `FreeMemory`.
    pub id: *const c_char,
    /// `Size` (`ctypes.c_uint64`) — exact byte count of the output texture
    /// buffer; pass this straight to `GetTextureDataForOutputParameter`.
    pub size: u64,
    /// `Index` (`ctypes.c_uint32`) — the parameter index used to address this
    /// output in `GetTextureDataForOutputParameter` (the Blender plugin passes
    /// `output.Index` — `InstaMAT_Utilities.py:2899,2901`).
    pub index: u32,
    /// `OutputType` (`ctypes.c_uint32`) — a [`VariableType`] discriminant.
    pub output_type: u32,
    /// `Type` (`ctypes.c_uint32`) — a [`PixelType`] discriminant.
    pub pixel_type: u32,
    /// `ColorSpaceType` (`ctypes.c_uint32`) — a [`ColorSpace`] discriminant.
    pub color_space_type: u32,
}

/// `class BackendType(enum.IntEnum)` — `interface.py:44-51`.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendType {
    Cpu = 0,
    Gpu = 1,
}

/// `class ExecutionFlags(enum.IntEnum)` — `interface.py:106-112`.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionFlags {
    None = 0,
    GrayscalePermutation = 1,
}

/// `class ExecutionFormat(enum.IntEnum)` — `interface.py:115-126`.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionFormat {
    Normalized8 = 0,
    Normalized16 = 1,
    FullRange16 = 2,
    FullRange32 = 3,
    Inherit = 4,
    DeriveFromFirstAvailableImageInput = 5,
    InheritFormatDeriveSizeFromFirstAvailableImageInput = 6,
}

/// `class PixelType(enum.IntEnum)` — `interface.py:129-137`. The `_fields_`
/// entry `Type` of `OutputParameterDefinition` holds one of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelType {
    Luminance,
    LuminanceAlpha,
    Rgb,
    Rgba,
}

impl PixelType {
    /// Maps the raw `u32` discriminant from `OutputParameterDefinition.pixel_type`.
    pub fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::Luminance),
            1 => Some(Self::LuminanceAlpha),
            2 => Some(Self::Rgb),
            3 => Some(Self::Rgba),
            _ => None,
        }
    }

    /// Bytes per pixel for this pixel type.
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Luminance => 1,
            Self::LuminanceAlpha => 2,
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }
}

/// `class ColorSpace(enum.IntEnum)` — `interface.py:140-147`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorSpace {
    Srgb,
    Linear,
    Auto,
}

impl ColorSpace {
    /// Maps the raw `u32` discriminant from
    /// `OutputParameterDefinition.color_space_type`.
    pub fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::Srgb),
            1 => Some(Self::Linear),
            2 => Some(Self::Auto),
            _ => None,
        }
    }
}

/// `class Rotation(enum.IntEnum)` — `interface.py:150-158`.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rotation {
    Degrees0 = 0,
    Degrees90 = 1,
    Degrees180 = 2,
    Degrees270 = 3,
}

/// Subset of `class VariableType(enum.IntEnum)` — `interface.py:53-87` — that
/// `bake.rs` checks to keep only image outputs. The Blender plugin filters out
/// `ElementMesh` / `ElementScene` outputs (`InstaMAT_Utilities.py:2895`); we
/// keep `ElementImage` (8) and `ElementImageGray` (13).
pub mod variable_type {
    /// `VariableType.ElementImage` — `interface.py:66`.
    pub const ELEMENT_IMAGE: u32 = 8;
    /// `VariableType.ElementMesh` — `interface.py:67`.
    pub const ELEMENT_MESH: u32 = 9;
    /// `VariableType.ElementImageGray` — `interface.py:71`.
    pub const ELEMENT_IMAGE_GRAY: u32 = 13;
    /// `VariableType.ElementScene` — `interface.py:85`.
    pub const ELEMENT_SCENE: u32 = 27;

    /// True for output types that carry texture pixel data.
    pub fn is_image(raw: u32) -> bool {
        raw == ELEMENT_IMAGE || raw == ELEMENT_IMAGE_GRAY
    }
}
