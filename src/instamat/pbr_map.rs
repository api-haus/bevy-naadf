//! Maps InstaMAT's *named* texture outputs onto `bevy_pbr::StandardMaterial`
//! PBR channels, handling the format mismatches between the two:
//!
//! - **Name matching.** InstaMAT element executions expose outputs as named
//!   `OutputParameterDefinition`s; we match case-insensitively (spaces removed),
//!   exactly as the Blender plugin does (`InstaMAT_Utilities.py` strips spaces
//!   when matching texture names).
//! - **RGB → RGBA.** `wgpu` has no 3-byte RGB texture format, so any 3-channel
//!   InstaMAT output is expanded to RGBA (opaque alpha) before becoming an
//!   `Image`. Single-channel `Luminance` outputs are expanded for packing.
//! - **Metallic + roughness packing.** Bevy samples roughness from **G** and
//!   metallic from **B** of one `metallic_roughness_texture`. InstaMAT emits
//!   them as *separate* grayscale outputs, so we pack them into one RGBA buffer
//!   (`R=0, G=roughness, B=metallic, A=255`).
//! - **Color space.** base color / emissive are sRGB; normal / roughness /
//!   metallic / AO are linear. We trust `OutputParameterDefinition.color_space`
//!   when it is `Srgb` / `Linear`, and fall back to the per-channel default
//!   otherwise.
//!
//! Pure functions over `Vec<BakedChannel>` → [`BakedTextureSet`]; no Bevy
//! `Asset`/`Image` construction happens here. `bake_output.rs` turns the
//! [`BakedTextureSet`] into PNG files + a `material.ron` manifest on disk.

use super::bake::BakedChannel;
use super::ffi::types::{ColorSpace, PixelType};

/// Stable `u32` discriminants for the handful of `wgpu` `TextureFormat`s this
/// pipeline produces. Stored in [`BakedTexture::format`] so the in-memory
/// surface carries no `wgpu` type; `bake_output.rs` reads it to decide the
/// channel's intended color space when writing `material.ron`.
pub mod texture_format {
    /// `TextureFormat::Rgba8UnormSrgb` — sRGB color data (base color, emissive).
    pub const RGBA8_UNORM_SRGB: u32 = 0;
    /// `TextureFormat::Rgba8Unorm` — linear data (normal, packed M/R, AO).
    pub const RGBA8_UNORM: u32 = 1;
}

/// One baked RGBA8 texture — pixels plus the dimensions and the stable
/// `texture_format` discriminant. Relocated here from the deleted v1 `asset.rs`;
/// `bake_output.rs` encodes each one to a PNG. Tightly packed: `width*height*4`
/// bytes.
#[derive(Debug, Clone)]
pub struct BakedTexture {
    /// Texture width in pixels.
    pub width: u32,
    /// Texture height in pixels.
    pub height: u32,
    /// `wgpu` `TextureFormat`, as a stable [`texture_format`] discriminant.
    /// `RGBA8_UNORM_SRGB` ⇒ the pixels are sRGB-encoded; `RGBA8_UNORM` ⇒ linear.
    /// Records the color-space intent `map_channels` chose per channel; the
    /// PNG writer derives the manifest's color space from channel identity, so
    /// this is consumed only by `pbr_map`'s own tests today, but it is the
    /// authoritative per-texture record and is kept on the struct deliberately.
    #[allow(dead_code)]
    pub format: u32,
    /// Raw RGBA8 pixel bytes, tightly packed for `width × height`.
    pub pixels: Vec<u8>,
}

/// A full set of baked PBR textures from one bake — the output of
/// [`map_channels`]. Renamed from v1's `BakedMaterialData`; the v1 Bevy `Asset`
/// coupling is gone. `bake_output.rs` writes this to disk as per-channel PNGs +
/// a `material.ron` manifest.
#[derive(Debug, Default)]
pub struct BakedTextureSet {
    /// sRGB base color / albedo.
    pub base_color: Option<BakedTexture>,
    /// Linear metallic+roughness, packed: roughness in G, metallic in B
    /// (Bevy's `StandardMaterial` sampling convention).
    pub metallic_roughness: Option<BakedTexture>,
    /// Linear tangent-space normal map.
    pub normal_map: Option<BakedTexture>,
    /// Linear ambient-occlusion map.
    pub occlusion: Option<BakedTexture>,
    /// sRGB emissive map.
    pub emissive: Option<BakedTexture>,
    /// Scalar roughness fallback for when InstaMAT emitted no roughness output.
    pub perceptual_roughness: f32,
    /// Scalar metallic fallback for when InstaMAT emitted no metallic output.
    pub metallic: f32,
}

/// Which `StandardMaterial` slot an InstaMAT output feeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Channel {
    BaseColor,
    Normal,
    Roughness,
    Metallic,
    Occlusion,
    Emissive,
}

/// Classifies an InstaMAT output name into a PBR [`Channel`], or `None` if it
/// is a channel v1 ignores (height, opacity, specular, sheen, subsurface, …).
/// Matching is case-insensitive with spaces removed.
fn classify(output_name: &str) -> Option<Channel> {
    let n: String = output_name
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase();
    // Order matters: check `normal` before generic `color` since an
    // "object space normal" output must not fall through to base color.
    if n.contains("normal") {
        Some(Channel::Normal)
    } else if n.contains("roughness") {
        Some(Channel::Roughness)
    } else if n.contains("metalness") || n.contains("metallic") {
        Some(Channel::Metallic)
    } else if n.contains("ambientocclusion") || n.contains("occlusion") || n == "ao" {
        Some(Channel::Occlusion)
    } else if n.contains("emissive") || n.contains("emission") {
        Some(Channel::Emissive)
    } else if n.contains("basecolor")
        || n.contains("albedo")
        || n.contains("diffuse")
        || n.contains("color")
    {
        Some(Channel::BaseColor)
    } else {
        None
    }
}

/// Returns `true` if the channel's pixels should be treated as sRGB. Trusts the
/// SDK's reported color space when it is definitive; otherwise falls back to the
/// per-channel default (base color / emissive sRGB, everything else linear).
fn is_srgb(channel: Channel, reported: Option<ColorSpace>) -> bool {
    match reported {
        Some(ColorSpace::Srgb) => true,
        Some(ColorSpace::Linear) => false,
        // `Auto` or unrecognized → per-channel default.
        _ => matches!(channel, Channel::BaseColor | Channel::Emissive),
    }
}

/// Expands a raw InstaMAT output buffer to tightly-packed RGBA8 (`width*height*4`
/// bytes). Handles the `Luminance` / `LuminanceAlpha` / `Rgb` / `Rgba` layouts;
/// an unknown/`None` pixel type is treated as `Rgba` if the byte count matches,
/// else the buffer is rejected.
fn to_rgba8(channel: &BakedChannel) -> Option<Vec<u8>> {
    let px = (channel.width as usize) * (channel.height as usize);
    let bytes = &channel.bytes;
    let expand = |bpp: usize, f: &dyn Fn(&[u8]) -> [u8; 4]| -> Option<Vec<u8>> {
        if bytes.len() < px * bpp {
            return None;
        }
        let mut out = Vec::with_capacity(px * 4);
        for i in 0..px {
            out.extend_from_slice(&f(&bytes[i * bpp..i * bpp + bpp]));
        }
        Some(out)
    };
    match channel.pixel_type {
        Some(PixelType::Luminance) => expand(1, &|s| [s[0], s[0], s[0], 255]),
        Some(PixelType::LuminanceAlpha) => expand(2, &|s| [s[0], s[0], s[0], s[1]]),
        Some(PixelType::Rgb) => expand(3, &|s| [s[0], s[1], s[2], 255]),
        Some(PixelType::Rgba) => expand(4, &|s| [s[0], s[1], s[2], s[3]]),
        None => {
            // Best effort: if the byte count is an exact RGBA fit, take it.
            if bytes.len() == px * 4 {
                Some(bytes.clone())
            } else {
                None
            }
        }
    }
}

/// Extracts a single grayscale channel (the R/luminance value per pixel) from a
/// raw InstaMAT output buffer — used for the metallic + roughness inputs to the
/// packing step. Returns `width*height` bytes.
fn to_grayscale(channel: &BakedChannel) -> Option<Vec<u8>> {
    let px = (channel.width as usize) * (channel.height as usize);
    let bytes = &channel.bytes;
    let bpp = channel.pixel_type?.bytes_per_pixel();
    if bytes.len() < px * bpp {
        return None;
    }
    // First byte of each pixel is the luminance / R value for every layout.
    Some((0..px).map(|i| bytes[i * bpp]).collect())
}

/// Builds a [`BakedTexture`] from an already-RGBA8 pixel buffer.
fn rgba_texture(width: u32, height: u32, format: u32, pixels: Vec<u8>) -> BakedTexture {
    BakedTexture { width, height, format, pixels }
}

/// Maps a full set of [`BakedChannel`]s from one bake into a
/// [`BakedTextureSet`] ready for `bake_output::write` to encode to disk.
///
/// - sRGB-vs-linear `TextureFormat` is chosen per channel.
/// - roughness + metallic are packed into one `metallic_roughness` texture
///   (`R=0, G=roughness, B=metallic, A=255`); if only one is present the other
///   channel is filled from the scalar default; if neither is present the
///   packed texture is omitted and the scalar fields drive shading.
pub fn map_channels(channels: &[BakedChannel]) -> BakedTextureSet {
    // StandardMaterial scalar defaults — used when InstaMAT emits no
    // metallic/roughness output (Bevy: perceptual_roughness 0.5, metallic 0.0).
    let mut data = BakedTextureSet {
        perceptual_roughness: 0.5,
        metallic: 0.0,
        ..Default::default()
    };

    // Grayscale buffers for the packing step, plus their dimensions.
    let mut roughness_gray: Option<(u32, u32, Vec<u8>)> = None;
    let mut metallic_gray: Option<(u32, u32, Vec<u8>)> = None;

    for ch in channels {
        let Some(channel) = classify(&ch.name) else {
            continue; // ignored v1 channel (height, opacity, …)
        };
        match channel {
            Channel::BaseColor => {
                if let Some(rgba) = to_rgba8(ch) {
                    let fmt = if is_srgb(channel, ch.color_space) {
                        texture_format::RGBA8_UNORM_SRGB
                    } else {
                        texture_format::RGBA8_UNORM
                    };
                    data.base_color = Some(rgba_texture(ch.width, ch.height, fmt, rgba));
                }
            }
            Channel::Normal => {
                if let Some(rgba) = to_rgba8(ch) {
                    // Normal maps are always linear.
                    data.normal_map =
                        Some(rgba_texture(ch.width, ch.height, texture_format::RGBA8_UNORM, rgba));
                }
            }
            Channel::Occlusion => {
                if let Some(rgba) = to_rgba8(ch) {
                    // AO is always linear.
                    data.occlusion =
                        Some(rgba_texture(ch.width, ch.height, texture_format::RGBA8_UNORM, rgba));
                }
            }
            Channel::Emissive => {
                if let Some(rgba) = to_rgba8(ch) {
                    let fmt = if is_srgb(channel, ch.color_space) {
                        texture_format::RGBA8_UNORM_SRGB
                    } else {
                        texture_format::RGBA8_UNORM
                    };
                    data.emissive = Some(rgba_texture(ch.width, ch.height, fmt, rgba));
                }
            }
            Channel::Roughness => {
                if let Some(g) = to_grayscale(ch) {
                    roughness_gray = Some((ch.width, ch.height, g));
                }
            }
            Channel::Metallic => {
                if let Some(g) = to_grayscale(ch) {
                    metallic_gray = Some((ch.width, ch.height, g));
                }
            }
        }
    }

    // Pack metallic + roughness into one RGBA8 (linear) texture.
    data.metallic_roughness = pack_metallic_roughness(
        roughness_gray.as_ref(),
        metallic_gray.as_ref(),
        data.perceptual_roughness,
        data.metallic,
    );

    data
}

/// Packs grayscale roughness + metallic buffers into one RGBA8 texture
/// (`R=0, G=roughness, B=metallic, A=255`, linear). Missing inputs are filled
/// from the scalar default. Returns `None` if neither input is present (the
/// scalar `StandardMaterial` fields then drive shading).
fn pack_metallic_roughness(
    roughness: Option<&(u32, u32, Vec<u8>)>,
    metallic: Option<&(u32, u32, Vec<u8>)>,
    roughness_scalar: f32,
    metallic_scalar: f32,
) -> Option<BakedTexture> {
    // Pick the dimensions from whichever input is present.
    let (width, height) = match (roughness, metallic) {
        (Some((w, h, _)), _) | (_, Some((w, h, _))) => (*w, *h),
        (None, None) => return None,
    };
    let px = (width as usize) * (height as usize);
    let rough_default = (roughness_scalar.clamp(0.0, 1.0) * 255.0).round() as u8;
    let metal_default = (metallic_scalar.clamp(0.0, 1.0) * 255.0).round() as u8;

    let mut pixels = Vec::with_capacity(px * 4);
    for i in 0..px {
        let g = roughness
            .and_then(|(_, _, buf)| buf.get(i).copied())
            .unwrap_or(rough_default);
        let b = metallic
            .and_then(|(_, _, buf)| buf.get(i).copied())
            .unwrap_or(metal_default);
        pixels.extend_from_slice(&[0, g, b, 255]);
    }
    Some(BakedTexture { width, height, format: texture_format::RGBA8_UNORM, pixels })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(name: &str, pt: PixelType, bytes: Vec<u8>) -> BakedChannel {
        BakedChannel {
            name: name.to_owned(),
            width: 2,
            height: 2,
            pixel_type: Some(pt),
            color_space: None,
            bytes,
        }
    }

    /// Roughness (G) and metallic (B) grayscale outputs pack into one RGBA8
    /// texture with the Bevy channel convention.
    #[test]
    fn packs_metallic_and_roughness_into_g_and_b() {
        // 2×2 grayscale buffers: roughness all 0x40, metallic all 0xC0.
        let rough = channel("Roughness", PixelType::Luminance, vec![0x40; 4]);
        let metal = channel("Metalness", PixelType::Luminance, vec![0xC0; 4]);
        let data = map_channels(&[rough, metal]);

        let mr = data.metallic_roughness.expect("packed texture present");
        assert_eq!(mr.width, 2);
        assert_eq!(mr.height, 2);
        assert_eq!(mr.format, texture_format::RGBA8_UNORM);
        assert_eq!(mr.pixels.len(), 2 * 2 * 4);
        // Every pixel: R=0, G=roughness(0x40), B=metallic(0xC0), A=255.
        for px in mr.pixels.chunks_exact(4) {
            assert_eq!(px, &[0x00, 0x40, 0xC0, 0xFF]);
        }
    }

    /// A roughness-only bake fills the metallic channel from the scalar default
    /// (0.0 → 0) rather than dropping the packed texture.
    #[test]
    fn roughness_only_fills_metallic_from_scalar_default() {
        let rough = channel("roughness", PixelType::Luminance, vec![0x80; 4]);
        let data = map_channels(&[rough]);
        let mr = data.metallic_roughness.expect("packed texture present");
        for px in mr.pixels.chunks_exact(4) {
            assert_eq!(px, &[0x00, 0x80, 0x00, 0xFF]);
        }
    }

    /// No metallic/roughness outputs → no packed texture; scalar fields stand.
    #[test]
    fn no_metallic_roughness_outputs_omits_packed_texture() {
        let base = channel("Base Color", PixelType::Rgb, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        let data = map_channels(&[base]);
        assert!(data.metallic_roughness.is_none());
        assert!(data.base_color.is_some());
        // Base color is sRGB by default.
        assert_eq!(data.base_color.unwrap().format, texture_format::RGBA8_UNORM_SRGB);
    }

    /// A 3-byte RGB output is expanded to 4-byte RGBA with opaque alpha.
    #[test]
    fn rgb_output_expands_to_rgba_with_opaque_alpha() {
        // 2×2 RGB = 12 bytes.
        let base = channel(
            "Albedo",
            PixelType::Rgb,
            vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120],
        );
        let data = map_channels(&[base]);
        let bc = data.base_color.expect("base color present");
        assert_eq!(bc.pixels.len(), 2 * 2 * 4);
        assert_eq!(&bc.pixels[0..4], &[10, 20, 30, 255]);
        assert_eq!(&bc.pixels[4..8], &[40, 50, 60, 255]);
    }

    /// The classifier prefers `normal` over the generic `color` substring so an
    /// "Object Space Normal" output never lands in base color.
    #[test]
    fn classifier_does_not_confuse_normal_with_color() {
        assert_eq!(classify("Object Space Normal"), Some(Channel::Normal));
        assert_eq!(classify("Base Color"), Some(Channel::BaseColor));
        assert_eq!(classify("Height"), None);
    }
}
