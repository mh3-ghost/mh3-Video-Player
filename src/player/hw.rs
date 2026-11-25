//! Direct3D11VA hardware decoding with a transparent software fallback.
//!
//! FFmpeg's own `avcodec_default_get_format` honours a device attached through
//! `AVCodecContext::hw_device_ctx`: it picks the matching hardware pixel format
//! and retries with a software format when the hardware path cannot start. That
//! keeps the fallback inside FFmpeg instead of a custom `get_format` callback.

use std::ptr;

use ffmpeg_next::ffi::{
    av_buffer_ref, av_buffer_unref, av_hwdevice_ctx_create, av_hwframe_transfer_data,
    avcodec_get_hw_config, AVBufferRef, AVCodecHWConfig, AVHWDeviceType, AVHWFramesContext,
};
use ffmpeg_next::util::format::Pixel;
use ffmpeg_next::util::frame::Video as RawVideoFrame;
use ffmpeg_next::Codec;

/// `AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX`: the caller supplies a device.
const HW_DEVICE_CTX_METHOD: i32 = 1;

/// An attached D3D11 device that must outlive the decoder using it.
pub struct HardwareDevice(*mut AVBufferRef);

// FFmpeg keeps an atomic reference count on the buffer, so releasing it from
// the decode thread that owns the decoder is safe.
unsafe impl Send for HardwareDevice {}

impl Drop for HardwareDevice {
    fn drop(&mut self) {
        unsafe { av_buffer_unref(&mut self.0) };
    }
}

/// True when this decoder advertises D3D11VA through a caller-supplied device.
fn supports_d3d11(codec: &Codec) -> bool {
    let mut index = 0;
    loop {
        let config: Option<&AVCodecHWConfig> =
            unsafe { avcodec_get_hw_config(codec.as_ptr(), index).as_ref() };
        let Some(config) = config else {
            return false;
        };
        if config.methods & HW_DEVICE_CTX_METHOD != 0
            && config.device_type == AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA
        {
            return true;
        }
        index += 1;
    }
}

/// Attach a D3D11VA device to `context` before the codec is opened.
///
/// Returns the device that keeps the hardware context alive, or `None` when
/// this build or machine cannot provide one; the caller then decodes in
/// software exactly as before.
pub fn attach(codec: &Codec, context: &mut ffmpeg_next::codec::Context) -> Option<HardwareDevice> {
    if !supports_d3d11(codec) {
        return None;
    }
    let mut device = ptr::null_mut();
    // SAFETY: FFmpeg writes a fresh reference into `device` on success.
    let created = unsafe {
        av_hwdevice_ctx_create(
            &mut device,
            AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
            ptr::null(),
            ptr::null_mut(),
            0,
        )
    };
    if created < 0 || device.is_null() {
        crate::utils::logger::info("hardware decoding unavailable; using software decoding");
        return None;
    }

    let device = HardwareDevice(device);
    // SAFETY: the context is not open yet, which is when FFmpeg expects the
    // device to be set. The decoder takes its own reference, so it stays valid
    // even if this wrapper is dropped first.
    unsafe {
        let raw = context.as_mut_ptr();
        (*raw).hw_device_ctx = av_buffer_ref(device.0);
    }
    crate::utils::logger::info("hardware decoding: D3D11VA");
    Some(device)
}

/// True when a decoded frame still lives on the GPU.
pub fn is_hardware_surface(pixel: Pixel) -> bool {
    matches!(pixel, Pixel::D3D11 | Pixel::D3D11VA_VLD)
}

/// Copy a hardware surface back into system memory.
pub fn download(frame: &RawVideoFrame, software: &mut RawVideoFrame) -> Option<()> {
    // SAFETY: hardware frames carry the live AVHWFramesContext that owns their
    // surfaces. It specifies the required CPU pixel format for a download.
    let context = unsafe {
        let frames = (*frame.as_ptr()).hw_frames_ctx.as_ref()?;
        frames.data.cast::<AVHWFramesContext>().as_ref()?
    };
    let format = Pixel::from(context.sw_format);
    if software.format() != format
        || software.width() != frame.width()
        || software.height() != frame.height()
    {
        *software = RawVideoFrame::empty();
    }
    // SAFETY: both frames are live for the call; FFmpeg allocates the
    // destination buffers itself and reports failure through the return code.
    let result = unsafe { av_hwframe_transfer_data(software.as_mut_ptr(), frame.as_ptr(), 0) };
    if result < 0 {
        crate::utils::logger::warn("hardware frame download failed");
        return None;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_gpu_pixel_formats_need_a_download() {
        assert!(is_hardware_surface(Pixel::D3D11));
        assert!(is_hardware_surface(Pixel::D3D11VA_VLD));
        assert!(!is_hardware_surface(Pixel::YUV420P));
        assert!(!is_hardware_surface(Pixel::RGBA));
    }
}
