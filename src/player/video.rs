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
                handle.set(image, self.options);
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
