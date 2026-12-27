//! Stereo fold-down for WASAPI loopback. WAVEFORMATEXTENSIBLE orders the
//! channels by increasing set bit of dwChannelMask:
//! https://learn.microsoft.com/en-us/windows/win32/api/mmreg/ns-mmreg-waveformatextensible

use std::f32::consts::FRAC_1_SQRT_2;

use anyhow::{Result, bail, ensure};

/// Build the matrix once when opening a source. The dedicated LFE channel
/// is omitted. Normalize both sides together to preserve the stereo image
/// and leave room for correlated full-scale signals.
pub struct StereoMix {
    weights: Vec<[f32; 2]>,
}

impl StereoMix {
    pub fn new(channels: u16, mask: u32) -> Result<Self> {
        let mut weights = match channels {
            0 => bail!("source has no channels"),
            1 => vec![[1.0, 1.0]],
            2 => vec![[1.0, 0.0], [0.0, 1.0]],
            _ => {
                ensure!(
                    mask.count_ones() == u32::from(channels),
                    "no reliable channel map for {channels} channels; select stereo on the source"
                );
                let mut weights = Vec::new();
                let surround = FRAC_1_SQRT_2;
                for bit in 0..32 {
                    let speaker = 1u32 << bit;
                    if mask & speaker == 0 {
                        continue;
                    }
                    weights.push(match speaker {
                        0x001 => [1.0, 0.0],                      // front left
                        0x002 => [0.0, 1.0],                      // front right
                        0x004 => [surround, surround],            // front center
                        0x008 => [0.0, 0.0],                      // LFE
                        0x010 | 0x040 | 0x200 => [surround, 0.0], // back, wide, side left
                        0x020 | 0x080 | 0x400 => [0.0, surround], // right
                        0x100 => [0.5, 0.5],                      // back center
                        _ => {
                            bail!("unsupported speaker mask {mask:#x}; select stereo on the source")
                        }
                    });
                }
                weights
            }
        };
        let gain = (0..2)
            .map(|side| weights.iter().map(|w| w[side]).sum::<f32>())
            .fold(1.0, f32::max);
        for weight in weights.iter_mut().flatten() {
            *weight /= gain;
        }
        Ok(Self { weights })
    }

    pub fn convert<T: Copy>(&self, samples: &[T], decode: impl Fn(T) -> f32, out: &mut Vec<f32>) {
        for frame in samples.chunks_exact(self.weights.len()) {
            match frame {
                [mono] => out.extend([decode(*mono); 2]),
                [left, right] => out.extend([decode(*left), decode(*right)]),
                _ => {
                    let mut stereo = [0.0, 0.0];
                    for (&sample, &[left, right]) in frame.iter().zip(&self.weights) {
                        let value = decode(sample);
                        stereo[0] += value * left;
                        stereo[1] += value * right;
                    }
                    out.extend(stereo);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mono_and_stereo_do_not_require_a_mask_or_lose_gain() {
        let mut out = Vec::new();
        StereoMix::new(1, 0)
            .unwrap()
            .convert(&[16384_i16], |v| f32::from(v) / 32768.0, &mut out);
        StereoMix::new(2, 3)
            .unwrap()
            .convert(&[0.75, -1.0], |v| v, &mut out);
        assert_eq!(out, [0.5, 0.5, 0.75, -1.0]);
    }

    #[test]
    fn surround_keeps_dialogue_and_routes_rears_without_clipping() {
        for (channels, mask) in [(6, 0x3f), (6, 0x60f), (8, 0x63f)] {
            let mix = StereoMix::new(channels, mask).unwrap();
            let n = usize::from(channels);
            let mut input = vec![0.0; n * 4];
            input[2] = 1.0; // center only
            input[n + 3] = 1.0; // LFE only
            input[3 * n - 1] = 1.0; // right surround only
            input[3 * n..].fill(1.0);
            let mut out = Vec::new();
            mix.convert(&input, |v| v, &mut out);
            assert!(out[0] > 0.0 && out[0] == out[1]);
            assert_eq!(&out[2..5], &[0.0; 3]);
            assert!(out[5] > 0.0);
            assert!(out[6..].iter().all(|v| (v - 1.0).abs() < 1e-6));
        }
    }

    #[test]
    fn ambiguous_multichannel_layouts_are_rejected() {
        for mask in [0, 3, 0x81f] {
            assert!(StereoMix::new(6, mask).is_err());
        }
    }
}
