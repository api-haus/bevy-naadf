//! Writes a [`BakedTextureSet`] to disk as per-channel PNG files plus a RON
//! manifest (`material.ron`). Pure filesystem I/O + PNG encoding — no InstaMAT,
//! no Bevy. The `image` crate is used only here (PNG *encoding*); it is gated by
//! the `instamat` Cargo feature.
//!
//! On-disk layout under `<out_dir>`:
//!
//! ```text
//!   base_color.png            present iff the bake produced a base-color output
//!   normal.png                present iff a normal output
//!   metallic_roughness.png    present iff roughness and/or metallic output (packed)
//!   occlusion.png             present iff an AO output
//!   emissive.png              present iff an emissive output
//!   material.ron              ALWAYS written — the manifest
//! ```
//!
//! Only channels the bake actually produced get a PNG; `material.ron` records
//! which are present so the game-side loader (`src/baked_material.rs`) loads
//! exactly the siblings that exist.

use std::io;
use std::path::Path;

use image::{ImageFormat, RgbaImage};
use serde::Serialize;

use super::pbr_map::{BakedTexture, BakedTextureSet};

/// Fixed sibling PNG filenames for each channel — see the layout table above.
const BASE_COLOR_PNG: &str = "base_color.png";
const NORMAL_PNG: &str = "normal.png";
const METALLIC_ROUGHNESS_PNG: &str = "metallic_roughness.png";
const OCCLUSION_PNG: &str = "occlusion.png";
const EMISSIVE_PNG: &str = "emissive.png";
/// The manifest filename — always written.
const MANIFEST: &str = "material.ron";

/// The `material.ron` schema, bake side. **Structurally identical** to
/// `crate::baked_material::MaterialRon` in the (feature-free) game crate — RON
/// is field-name-keyed, so the two round-trip. Keep the field names in sync with
/// `src/baked_material.rs::MaterialRon`.
#[derive(Serialize, Debug)]
struct MaterialRonOut {
    /// Material name (from the `.imp` file stem; informational).
    name: String,
    /// Sibling PNG filename relative to `material.ron`'s own directory, or
    /// `None` when the channel was not baked.
    base_color: Option<String>,
    /// Sibling normal-map PNG, or `None`.
    normal: Option<String>,
    /// Sibling packed metallic/roughness PNG (roughness G, metallic B), or `None`.
    metallic_roughness: Option<String>,
    /// Sibling ambient-occlusion PNG, or `None`.
    occlusion: Option<String>,
    /// Sibling emissive PNG, or `None`.
    emissive: Option<String>,
    /// Scalar roughness fallback for channels that were not baked (mirrors
    /// `StandardMaterial::perceptual_roughness` default 0.5).
    perceptual_roughness: f32,
    /// Scalar metallic fallback (mirrors `StandardMaterial::metallic` default 0.0).
    metallic: f32,
    /// `true` iff `emissive` is `Some` — tells the loader to drive the emissive
    /// color at white so the emissive map is visible.
    emissive_is_textured: bool,
}

/// Maps an [`image::ImageError`] into an [`io::Error`] so the whole writer has a
/// single error type the bake binary can `Display`.
fn image_err(e: image::ImageError) -> io::Error {
    io::Error::new(io::ErrorKind::Other, format!("PNG encode failed: {e}"))
}

/// Encodes one [`BakedTexture`] to a PNG at `<out_dir>/<filename>`. The pixel
/// bytes are written exactly as `pbr_map` produced them — sRGB-encoded for base
/// color / emissive, linear for normal / metallic_roughness / occlusion. PNG
/// carries no color-space tag we depend on; `material.ron` records the intended
/// space and the game-side loader forces the right `TextureFormat`.
fn write_png(tex: &BakedTexture, out_dir: &Path, filename: &str) -> io::Result<()> {
    let img = RgbaImage::from_raw(tex.width, tex.height, tex.pixels.clone()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "baked texture {filename} has {} bytes, expected {} for {}x{} RGBA8",
                tex.pixels.len(),
                tex.width as usize * tex.height as usize * 4,
                tex.width,
                tex.height,
            ),
        )
    })?;
    img.save_with_format(out_dir.join(filename), ImageFormat::Png)
        .map_err(image_err)
}

/// Writes `set` to `out_dir` as per-channel PNG files plus a `material.ron`
/// manifest. Creates `out_dir` (and any missing parents) if absent. `name` is
/// the material name recorded in the manifest (informational — derived from the
/// `.imp` file stem); it is **not** used for path construction.
///
/// Returns the list of files written (relative filenames), for the bake tool's
/// success summary. `material.ron` is always the last entry.
pub fn write(set: &BakedTextureSet, out_dir: &Path, name: &str) -> io::Result<Vec<String>> {
    std::fs::create_dir_all(out_dir)?;

    let mut written = Vec::new();

    // Encode each present channel to its fixed-name PNG.
    let mut emit = |tex: &Option<BakedTexture>, filename: &str| -> io::Result<Option<String>> {
        match tex {
            Some(t) => {
                write_png(t, out_dir, filename)?;
                written.push(filename.to_owned());
                Ok(Some(filename.to_owned()))
            }
            None => Ok(None),
        }
    };

    let base_color = emit(&set.base_color, BASE_COLOR_PNG)?;
    let normal = emit(&set.normal_map, NORMAL_PNG)?;
    let metallic_roughness = emit(&set.metallic_roughness, METALLIC_ROUGHNESS_PNG)?;
    let occlusion = emit(&set.occlusion, OCCLUSION_PNG)?;
    let emissive = emit(&set.emissive, EMISSIVE_PNG)?;

    let emissive_is_textured = emissive.is_some();

    let manifest = MaterialRonOut {
        name: name.to_owned(),
        base_color,
        normal,
        metallic_roughness,
        occlusion,
        emissive,
        perceptual_roughness: set.perceptual_roughness,
        metallic: set.metallic,
        emissive_is_textured,
    };

    // RON-serialize the manifest, pretty-printed for a human-readable, diffable
    // committed file.
    let ron_text = ron::ser::to_string_pretty(&manifest, ron::ser::PrettyConfig::default())
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("RON serialize failed: {e}")))?;
    std::fs::write(out_dir.join(MANIFEST), ron_text)?;
    written.push(MANIFEST.to_owned());

    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::super::pbr_map::texture_format;
    use super::*;

    fn solid_texture(w: u32, h: u32, format: u32, rgba: [u8; 4]) -> BakedTexture {
        let mut pixels = Vec::with_capacity((w * h) as usize * 4);
        for _ in 0..(w * h) {
            pixels.extend_from_slice(&rgba);
        }
        BakedTexture { width: w, height: h, format, pixels }
    }

    /// `write` creates the out-dir, encodes a PNG per present channel, omits
    /// PNGs for absent channels, and writes a re-parseable `material.ron` whose
    /// `Some(...)` filenames match the PNGs that actually landed on disk.
    #[test]
    fn write_emits_present_channels_and_a_reparseable_manifest() {
        let mut scratch = std::env::temp_dir();
        scratch.push(format!("instamat_bake_output_test_{}", std::process::id()));
        // Fresh dir each run.
        let _ = std::fs::remove_dir_all(&scratch);

        let set = BakedTextureSet {
            base_color: Some(solid_texture(
                2,
                2,
                texture_format::RGBA8_UNORM_SRGB,
                [200, 100, 50, 255],
            )),
            metallic_roughness: Some(solid_texture(
                2,
                2,
                texture_format::RGBA8_UNORM,
                [0, 128, 64, 255],
            )),
            // normal / occlusion / emissive absent.
            normal_map: None,
            occlusion: None,
            emissive: None,
            perceptual_roughness: 0.5,
            metallic: 0.0,
        };

        let written = write(&set, &scratch, "scratch_material").expect("write succeeds");

        // base_color.png, metallic_roughness.png, material.ron — in that order.
        assert_eq!(
            written,
            vec![
                "base_color.png".to_owned(),
                "metallic_roughness.png".to_owned(),
                "material.ron".to_owned(),
            ]
        );
        assert!(scratch.join("base_color.png").is_file());
        assert!(scratch.join("metallic_roughness.png").is_file());
        // Absent channels produced no PNG.
        assert!(!scratch.join("normal.png").exists());
        assert!(!scratch.join("occlusion.png").exists());
        assert!(!scratch.join("emissive.png").exists());

        // material.ron re-parses into the structurally-identical game-side
        // schema shape, and its present filenames match the PNGs on disk.
        #[derive(serde::Deserialize)]
        struct RoundTrip {
            name: String,
            base_color: Option<String>,
            normal: Option<String>,
            metallic_roughness: Option<String>,
            occlusion: Option<String>,
            emissive: Option<String>,
            perceptual_roughness: f32,
            metallic: f32,
            emissive_is_textured: bool,
        }
        let ron_bytes = std::fs::read(scratch.join("material.ron")).expect("manifest readable");
        let rt: RoundTrip =
            ron::de::from_bytes(&ron_bytes).expect("material.ron matches the schema shape");
        assert_eq!(rt.name, "scratch_material");
        assert_eq!(rt.base_color.as_deref(), Some("base_color.png"));
        assert_eq!(rt.normal, None);
        assert_eq!(rt.metallic_roughness.as_deref(), Some("metallic_roughness.png"));
        assert_eq!(rt.occlusion, None);
        assert_eq!(rt.emissive, None);
        assert_eq!(rt.perceptual_roughness, 0.5);
        assert_eq!(rt.metallic, 0.0);
        assert!(!rt.emissive_is_textured);

        // Cleanup.
        let _ = std::fs::remove_dir_all(&scratch);
    }
}
