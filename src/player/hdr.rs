//! HDR to SDR tone mapping.
//!
//! FFmpeg in this build has no `zscale`, so the transfer function is undone
//! here instead of inside a filter graph. The picture arrives as 8-bit R'G'B'
//! that still carries the PQ (SMPTE 2084) or HLG (ARIB STD-B67) signal; the
//! curve below decodes it to linear light, rolls the highlights off from the
//! 1000-nit reference down to SDR white and re-encodes with the sRGB transfer.
//! One 256-entry table serves all three channels, so a 4K frame costs a single
//! pass over the pixels.

use ffmpeg_next::util::color::TransferCharacteristic;

/// SDR white point and the peak HDR content is mapped down from.
const SDR_NITS: f64 = 100.0;
const HDR_PEAK_NITS: f64 = 1000.0;

/// 256-entry lookup table: code value in, SDR code value out.
pub(super) struct ToneCurve {
    table: [u8; 256],
}

/// Which HDR transfer the picture carries.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Hdr {
    Pq,
    Hlg,
}

impl Hdr {
    /// Only an explicit HDR transfer function counts. Files that merely happen
    /// to be 10-bit but say nothing about their transfer are left alone.
    pub fn of(transfer: TransferCharacteristic) -> Option<Self> {
        match transfer {
            TransferCharacteristic::SMPTE2084 => Some(Hdr::Pq),
            TransferCharacteristic::ARIB_STD_B67 => Some(Hdr::Hlg),
            _ => None,
        }
    }
}

impl ToneCurve {
    pub fn new(hdr: Hdr) -> Self {
        let mut table = [0u8; 256];
        for (code, out) in table.iter_mut().enumerate() {
            let signal = code as f64 / 255.0;
            let linear = match hdr {
                Hdr::Pq => pq_eotf(signal),
                Hdr::Hlg => hlg_eotf(signal),
            };
            let mapped = tone_map(linear);
            *out = (srgb_oetf(mapped) * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        Self { table }
    }

    /// Map RGB in place, leaving alpha untouched.
    pub fn apply(&self, rgba: &mut [u8]) {
        for pixel in rgba.chunks_mut(4) {
            if pixel.len() < 3 {
                break;
            }
            pixel[0] = self.table[pixel[0] as usize];
            pixel[1] = self.table[pixel[1] as usize];
            pixel[2] = self.table[pixel[2] as usize];
        }
    }
}

/// SMPTE ST 2084 EOTF: PQ signal to light relative to 10000 nits (0..1).
fn pq_eotf(signal: f64) -> f64 {
    const M1: f64 = 0.1593017578125;
    const M2: f64 = 78.84375;
    const C1: f64 = 0.8359375;
    const C2: f64 = 18.8515625;
    const C3: f64 = 18.6875;
    let e = signal.clamp(0.0, 1.0).powf(1.0 / M2);
    let numerator = (e - C1).max(0.0);
    let denominator = C2 - C3 * e;
    if denominator <= 0.0 {
        return 1.0;
    }
    (numerator / denominator).powf(1.0 / M1)
}

/// BT.2100 HLG inverse OETF followed by the 1.2 system gamma.
fn hlg_eotf(signal: f64) -> f64 {
    const A: f64 = 0.17883277;
    const B: f64 = 0.28466892;
    const C: f64 = 0.55991073;
    let e = signal.clamp(0.0, 1.0);
    let scene = if e <= 0.5 {
        e * e / 3.0
    } else {
        (((e - C) / A).exp() + B) / 12.0
    };
    scene.powf(1.2)
}

/// Extended Reinhard: SDR white stays put and the rest rolls off to the peak.
fn tone_map(linear: f64) -> f64 {
    let x = linear * 10_000.0 / SDR_NITS; // in SDR whites
    let peak = HDR_PEAK_NITS / SDR_NITS;
    let y = x * (1.0 + x / (peak * peak)) / (1.0 + x);
    y.clamp(0.0, 1.0)
}

fn srgb_oetf(linear: f64) -> f64 {
    let value = linear.clamp(0.0, 1.0);
    if value <= 0.003_130_8 {
        12.92 * value
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_black_and_white_stay_at_the_ends() {
        let curve = ToneCurve::new(Hdr::Pq);
        assert_eq!(curve.table[0], 0);
        assert!(curve.table[255] >= 250);
    }

    #[test]
    fn the_curve_is_monotone() {
        for hdr in [Hdr::Pq, Hdr::Hlg] {
            let curve = ToneCurve::new(hdr);
            for i in 1..256 {
                assert!(
                    curve.table[i] >= curve.table[i - 1],
                    "{hdr:?} drops at {i}: {} -> {}",
                    curve.table[i - 1],
                    curve.table[i]
                );
            }
        }
    }

    #[test]
    fn pq_mid_grey_lands_near_sdr_white() {
        // PQ 0.5 is about 92 nits, i.e. almost SDR white by design.
        let curve = ToneCurve::new(Hdr::Pq);
        assert!(
            (150..=230).contains(&curve.table[128]),
            "{}",
            curve.table[128]
        );
    }

    #[test]
    fn apply_leaves_alpha_alone() {
        let curve = ToneCurve::new(Hdr::Pq);
        let mut rgba = vec![0u8, 128, 255, 7, 128, 128, 128, 200];
        curve.apply(&mut rgba);
        assert_eq!(rgba[3], 7);
        assert_eq!(rgba[7], 200);
    }

    /// A 4K frame has to be cheap enough to stay inside the frame budget.
    #[test]
    #[ignore]
    fn tone_mapping_a_4k_frame_is_fast() {
        let curve = ToneCurve::new(Hdr::Pq);
        let mut rgba = vec![128u8; 3840 * 2160 * 4];
        let start = std::time::Instant::now();
        const RUNS: u32 = 10;
        for _ in 0..RUNS {
            curve.apply(&mut rgba);
        }
        let per_frame = start.elapsed() / RUNS;
        println!("4K tone map: {per_frame:?} per frame");
        assert!(
            per_frame < std::time::Duration::from_millis(40),
            "{per_frame:?}"
        );
    }
}
