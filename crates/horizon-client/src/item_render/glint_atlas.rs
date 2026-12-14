//! Vanilla item-atlas coordinates for GUI glint; the HUD's unrelated packing cannot supply them.
use crate::{atlas_sources, hud::Rect};
use horizon_assets::animation::AnimationMetadata;
use horizon_assets::resource_source::ResourceSource;
use std::collections::HashMap;

type Entry = (String, u32, u32);

#[derive(Default)]
pub(super) struct Sprites {
    entries: Vec<Entry>,
    rejected: Vec<String>,
}

#[cfg(test)]
pub(super) fn load(
    root: &ResourceSource,
    padding: u32,
    maximum: u32,
) -> crate::Result<HashMap<String, Rect>> {
    pack(&read(root), padding, maximum)
}

/// `SpriteSourceList.list` and `SpriteResourceLoader.loadSprite` for the non-mipmapped ITEMS atlas.
pub(super) fn read(root: &ResourceSource) -> Sprites {
    let sources = atlas_sources::atlases(root);
    let sources = sources
        .get("minecraft:items")
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let textures = atlas_sources::list_textures(root);
    let decode = |name: &str, dir: &str| {
        crate::hud::decode_bytes(
            &root
                .read(&atlas_sources::texture_resource(name, dir))
                .ok()?,
        )
        .ok()
    };
    let mut entries = vec![("minecraft:missingno".into(), 16, 16)];
    let mut rejected = Vec::new();
    for (id, origin) in atlas_sources::list(sources, &textures, &mut atlas_sources::unasked) {
        let dimensions = match &origin {
            atlas_sources::SpriteOrigin::File(texture) => (|| {
                let (w, h, _) = decode(texture, "textures")?;
                let path = format!(
                    "{}.mcmeta",
                    atlas_sources::texture_resource(texture, "textures")
                );
                let metadata = root
                    .read_to_string(&path)
                    .ok()
                    .map(|text| serde_json::from_str::<serde_json::Value>(&text))
                    .transpose()
                    .ok()?;
                if let Some(metadata) = &metadata {
                    metadata.as_object()?;
                    if let Some(texture) = metadata.get("texture") {
                        texture_metadata(texture)?;
                    }
                }
                let size = match metadata.as_ref().and_then(|v| v.get("animation")) {
                    Some(animation) => AnimationMetadata::from_json(&animation.to_string())
                        .ok()?
                        .frame_size(w as i32, h as i32)
                        .map(|x| x as u32),
                    None => [w, h],
                };
                (size[0] > 0
                    && size[1] > 0
                    && w.is_multiple_of(size[0])
                    && h.is_multiple_of(size[1]))
                .then_some((size[0], size[1]))
            })(),
            // Generated sprites have empty resource metadata, so their whole image is one frame.
            _ => atlas_sources::generate(&origin, &decode).map(|(w, h, _)| (w, h)),
        };
        if let Some((w, h)) = dimensions {
            entries.push((id, w, h));
        } else {
            rejected.push(id);
        }
    }
    Sprites { entries, rejected }
}

pub(super) fn pack(
    input: &Sprites,
    padding: u32,
    maximum: u32,
) -> crate::Result<HashMap<String, Rect>> {
    let mut sprites = stitch(&input.entries, padding, maximum).ok_or_else(|| {
        std::io::Error::other(format!(
            "item atlas does not fit texture limit {maximum} with padding {padding}"
        ))
    })?;
    // TextureAtlas.getSprite returns missingno for rejected or unplaced source sprites.
    if sprites.len() < input.entries.len() + input.rejected.len()
        && let Some(missing) = sprites.get("missingno").copied()
    {
        let names = input.entries.iter().map(|(name, _, _)| name);
        for name in names.chain(&input.rejected) {
            let name = super::sprite_name(name);
            if !sprites.contains_key(name) {
                sprites.insert(name.to_owned(), missing);
            }
        }
    }
    Ok(sprites)
}

/// `TextureMetadataSection.CODEC`: invalid fields reject the sprite, even without mipmaps.
fn texture_metadata(section: &serde_json::Value) -> Option<()> {
    let fields = section.as_object()?;
    for (name, value) in fields.iter().filter(|(_, value)| !value.is_null()) {
        let valid = match name.as_str() {
            "blur" | "clamp" => value.is_boolean(),
            "mipmap_strategy" => matches!(
                value.as_str(),
                Some("auto" | "mean" | "cutout" | "strict_cutout" | "dark_cutout")
            ),
            "alpha_cutoff_bias" => value.is_number(),
            _ => true,
        };
        if !valid {
            return None;
        }
    }
    Some(())
}

/// `Stitcher.stitch/expand`: mip level zero, padding from the filtering option.
fn stitch(entries: &[Entry], padding: u32, maximum: u32) -> Option<HashMap<String, Rect>> {
    let mut order: Vec<_> = entries
        .iter()
        .enumerate()
        .map(|(i, (name, w, h))| {
            let (ns, path) = name.split_once(':').unwrap_or(("minecraft", name));
            (i, w + padding * 2, h + padding * 2, path, ns)
        })
        .collect();
    order.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then(b.1.cmp(&a.1))
            .then(a.3.cmp(b.3))
            .then(a.4.cmp(b.4))
    });
    let layout = horizon_client_render::atlas_stitch::stitch(
        order.into_iter().map(|(index, w, h, _, _)| (index, [w, h])),
        maximum,
    )?;
    let mut out = HashMap::with_capacity(entries.len());
    for (index, [x, y]) in layout.placements() {
        let (name, w, h) = &entries[index];
        let (x, y) = (x + padding, y + padding);
        out.insert(
            super::sprite_name(name).to_owned(),
            Rect {
                u0: x as f32 / layout.width as f32,
                v0: y as f32 / layout.height as f32,
                u1: (x + w) as f32 / layout.width as f32,
                v1: (y + h) as f32 / layout.height as f32,
                w: *w,
                h: *h,
            },
        );
    }
    Some(out)
}
