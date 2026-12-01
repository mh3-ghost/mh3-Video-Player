//! A GPU-side video texture that is written in place.
//!
//! The old code allocated a brand-new egui texture for every frame and never
//! freed it, which leaks GPU memory at the frame rate. This type registers one
//! texture id and then only pushes `ImageDelta`s into it.

use egui::{ColorImage, TextureHandle, TextureId, TextureOptions};

/// Owns the texture used to draw video frames.
pub struct VideoTexture {
    handle: Option<TextureHandle>,
    pub size: (u32, u32),
    options: TextureOptions,
}

impl VideoTexture {
    pub fn new() -> Self {
        Self {
            handle: None,
            size: (0, 0),
            options: TextureOptions::LINEAR,
        }
    }

    pub fn id(&self) -> Option<TextureId> {
        self.handle.as_ref().map(|h| h.id())
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Upload RGBA bytes. Reuses the existing texture when the size is unchanged.
    pub fn upload(&mut self, ctx: &egui::Context, width: u32, height: u32, data: &[u8]) {
        if width == 0 || height == 0 {
            return;
        }
        let expected = (width as usize) * (height as usize) * 4;
        if data.len() < expected {
            return;
        }
        let image = ColorImage::from_rgba_unmultiplied(
            [width as usize, height as usize],
            &data[..expected],
        );

        match self.handle.as_mut() {
            Some(handle) if self.size == (width, height) => {
                // egui-wgpu reallocates on a full delta. A subregion starting
                // at the origin writes into the existing GPU texture.
                handle.set_partial([0, 0], image, self.options);
            }
            _ => {
                self.size = (width, height);
                self.handle = Some(ctx.load_texture("video-frame", image, self.options));
            }
        }
    }

    pub fn clear(&mut self) {
        self.handle = None;
        self.size = (0, 0);
    }
}

impl Default for VideoTexture {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_size_updates_reuse_the_texture_and_replacement_releases_it() {
        let ctx = egui::Context::default();
        let mut texture = VideoTexture::new();
        let first = ctx.run(Default::default(), |ctx| {
            texture.upload(ctx, 2, 2, &[255; 16]);
        });
        let first_id = texture.id().unwrap();
        assert!(first
            .textures_delta
            .set
            .iter()
            .any(|(id, delta)| { *id == first_id && delta.pos.is_none() }));

        let next = ctx.run(Default::default(), |ctx| {
            texture.upload(ctx, 2, 2, &[128; 16]);
        });
        assert_eq!(texture.id(), Some(first_id));
        assert!(next
            .textures_delta
            .set
            .iter()
            .any(|(id, delta)| { *id == first_id && delta.pos == Some([0, 0]) }));

        let replacement = ctx.run(Default::default(), |ctx| {
            texture.upload(ctx, 3, 2, &[255; 24]);
        });
        let replacement_id = texture.id().unwrap();
        assert_ne!(first_id, replacement_id);
        assert!(replacement.textures_delta.free.contains(&first_id));

        let cleared = ctx.run(Default::default(), |_| texture.clear());
        assert!(cleared.textures_delta.free.contains(&replacement_id));
    }
}
