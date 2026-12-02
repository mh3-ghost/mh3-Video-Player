//! A GPU-side video texture that is written in place.
//!
//! Frames arrive as tightly packed RGBA8 rows. They are written straight into a
//! wgpu texture registered with egui's renderer, so no `ColorImage` is built and
//! no pixel is converted to `Color32` on the way to the GPU. The old code
//! allocated a brand-new egui texture for every frame and never freed it, which
//! leaks GPU memory at the frame rate; this type keeps one texture per size.

use egui::TextureId;

/// Matches the format egui uses for its own textures, so colours are unchanged.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

pub struct VideoTexture {
    handle: Option<wgpu::Texture>,
    id: Option<TextureId>,
    size: (u32, u32),
}

impl Default for VideoTexture {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoTexture {
    pub fn new() -> Self {
        Self {
            handle: None,
            id: None,
            size: (0, 0),
        }
    }

    pub fn id(&self) -> Option<TextureId> {
        self.id
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Bytes a `width` x `height` RGBA8 frame must contain.
    fn needed(width: u32, height: u32) -> usize {
        width as usize * height as usize * 4
    }

    /// Write one tightly packed RGBA8 frame into the texture, registering a new
    /// one only when the size changes. Returns false when the data is too short.
    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        renderer: &mut egui_wgpu::Renderer,
        width: u32,
        height: u32,
        data: &[u8],
    ) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        let needed = Self::needed(width, height);
        if data.len() < needed {
            return false;
        }
        if self.size != (width, height) || self.handle.is_none() {
            self.release(renderer);
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("video-frame"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.id =
                Some(renderer.register_native_texture(device, &view, wgpu::FilterMode::Linear));
            self.handle = Some(texture);
            self.size = (width, height);
        }
        let Some(texture) = self.handle.as_ref() else {
            return false;
        };
        queue.write_texture(
            wgpu::ImageCopyTexture {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &data[..needed],
            wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        true
    }

    /// Forget the picture between files. The registered texture is released on
    /// the next `upload`, where the renderer is available.
    pub fn clear(&mut self, renderer: &mut egui_wgpu::Renderer) {
        self.release(renderer);
    }

    fn release(&mut self, renderer: &mut egui_wgpu::Renderer) {
        if let Some(id) = self.id.take() {
            renderer.free_texture(&id);
        }
        self.handle = None;
        self.size = (0, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A headless device for the bookkeeping tests. Returns None where no
    /// adapter exists (software-only CI images), so the tests simply stop.
    fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            force_fallback_adapter: false,
            compatible_surface: None,
        }))?;
        pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("video-texture-test"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
            },
            None,
        ))
        .ok()
    }

    #[test]
    fn texture_is_reused_for_the_same_size_and_replaced_on_resize() {
        let Some((device, queue)) = device() else {
            return;
        };
        let mut renderer = egui_wgpu::Renderer::new(&device, FORMAT, None, 1);
        let mut texture = VideoTexture::new();
        let frame = vec![0u8; 32 * 18 * 4];
        assert!(texture.upload(&device, &queue, &mut renderer, 32, 18, &frame));
        let first = texture.id().expect("registered");
        assert_eq!(texture.size(), (32, 18));

        assert!(texture.upload(&device, &queue, &mut renderer, 32, 18, &frame));
        assert_eq!(texture.id(), Some(first), "same size keeps the texture");

        assert!(texture.upload(
            &device,
            &queue,
            &mut renderer,
            64,
            18,
            &vec![0; 64 * 18 * 4]
        ));
        assert_ne!(texture.id(), Some(first), "resize needs a new texture");
        assert_eq!(texture.size(), (64, 18));

        // 1366 * 4 is not a multiple of the 256-byte copy pitch, so wgpu has to
        // repack the rows itself; the upload must still succeed.
        assert!(texture.upload(
            &device,
            &queue,
            &mut renderer,
            1366,
            18,
            &vec![0; 1366 * 18 * 4]
        ));
        assert_eq!(texture.size(), (1366, 18));
    }

    /// Compare the per-pixel `ColorImage` conversion the player used to do on
    /// every 4K frame with the direct texture upload it does now. Manual run:
    /// `cargo test --release -- --ignored --nocapture benchmark_4k_upload`
    #[test]
    #[ignore = "manual benchmark"]
    fn benchmark_4k_upload() {
        use std::time::Instant;
        let Some((device, queue)) = device() else {
            eprintln!("no adapter available; benchmark skipped");
            return;
        };
        let (width, height) = (3840usize, 2160usize);
        let frame = vec![0u8; width * height * 4];
        let passes = 30;

        let started = Instant::now();
        let mut sink = 0usize;
        for _ in 0..passes {
            let image = egui::ColorImage::from_rgba_unmultiplied([width, height], &frame);
            sink += image.pixels.len();
        }
        let color_image = started.elapsed();

        let mut renderer = egui_wgpu::Renderer::new(&device, FORMAT, None, 1);
        let mut texture = VideoTexture::new();
        let started = Instant::now();
        for _ in 0..passes {
            assert!(texture.upload(
                &device,
                &queue,
                &mut renderer,
                width as u32,
                height as u32,
                &frame
            ));
        }
        let direct = started.elapsed();
        device.poll(wgpu::Maintain::Wait);

        let per_color = color_image.as_secs_f64() / passes as f64 * 1000.0;
        let per_direct = direct.as_secs_f64() / passes as f64 * 1000.0;
        println!(
            "4K frame, {passes} passes ({sink} pixels checked):\n  ColorImage::from_rgba_unmultiplied {per_color:.2} ms/frame\n  direct texture upload             {per_direct:.2} ms/frame"
        );
    }

    #[test]
    fn short_frames_are_rejected() {
        let Some((device, queue)) = device() else {
            return;
        };
        let mut renderer = egui_wgpu::Renderer::new(&device, FORMAT, None, 1);
        let mut texture = VideoTexture::new();
        assert!(!texture.upload(&device, &queue, &mut renderer, 32, 18, &[0u8; 8]));
        assert_eq!(texture.size(), (0, 0));
    }
}
