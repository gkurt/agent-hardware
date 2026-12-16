//! An SBC decoder: the low-complexity subband codec every A2DP device has (A2DP 1.4,
//! Appendix B). A frame carries 4 to 16 blocks of 4 or 8 subband samples per channel, each
//! quantised to the bits a bit allocation gives it from the frame's scale factors; the decoder
//! reconstructs them and runs the synthesis filterbank (§B.6). It works in floating point, as
//! the spec's description does, so its output is within a step of a fixed-point decoder's.

/// The prototype filter for 4 subbands (Table 8.23), read row-wise.
const PROTO_4_40: [f64; 40] = [
    0.00000000E+00,
    5.36548976E-04,
    1.49188357E-03,
    2.73370904E-03, //
    3.83720193E-03,
    3.89205149E-03,
    1.86581691E-03,
    -3.06012286E-03,
    1.09137620E-02,
    2.04385087E-02,
    2.88757392E-02,
    3.21939290E-02,
    2.58767811E-02,
    6.13245186E-03,
    -2.88217274E-02,
    -7.76463494E-02,
    1.35593274E-01,
    1.94987841E-01,
    2.46636662E-01,
    2.81828203E-01,
    2.94315332E-01,
    2.81828203E-01,
    2.46636662E-01,
    1.94987841E-01,
    -1.35593274E-01,
    -7.76463494E-02,
    -2.88217274E-02,
    6.13245186E-03,
    2.58767811E-02,
    3.21939290E-02,
    2.88757392E-02,
    2.04385087E-02,
    -1.09137620E-02,
    -3.06012286E-03,
    1.86581691E-03,
    3.89205149E-03,
    3.83720193E-03,
    2.73370904E-03,
    1.49188357E-03,
    5.36548976E-04,
];

/// The prototype filter for 8 subbands (Table 8.24), read row-wise.
const PROTO_8_80: [f64; 80] = [
    0.00000000E+00,
    1.56575398E-04,
    3.43256425E-04,
    5.54620202E-04, //
    8.23919506E-04,
    1.13992507E-03,
    1.47640169E-03,
    1.78371725E-03,
    2.01182542E-03,
    2.10371989E-03,
    1.99454554E-03,
    1.61656283E-03,
    9.02154502E-04,
    -1.78805361E-04,
    -1.64973098E-03,
    -3.49717454E-03,
    5.65949473E-03,
    8.02941163E-03,
    1.04584443E-02,
    1.27472335E-02,
    1.46525263E-02,
    1.59045603E-02,
    1.62208471E-02,
    1.53184106E-02,
    1.29371806E-02,
    8.85757540E-03,
    2.92408442E-03,
    -4.91578024E-03,
    -1.46404076E-02,
    -2.61098752E-02,
    -3.90751381E-02,
    -5.31873032E-02,
    6.79989431E-02,
    8.29847578E-02,
    9.75753918E-02,
    1.11196689E-01,
    1.23264548E-01,
    1.33264415E-01,
    1.40753505E-01,
    1.45389847E-01,
    1.46955068E-01,
    1.45389847E-01,
    1.40753505E-01,
    1.33264415E-01,
    1.23264548E-01,
    1.11196689E-01,
    9.75753918E-02,
    8.29847578E-02,
    -6.79989431E-02,
    -5.31873032E-02,
    -3.90751381E-02,
    -2.61098752E-02,
    -1.46404076E-02,
    -4.91578024E-03,
    2.92408442E-03,
    8.85757540E-03,
    1.29371806E-02,
    1.53184106E-02,
    1.62208471E-02,
    1.59045603E-02,
    1.46525263E-02,
    1.27472335E-02,
    1.04584443E-02,
    8.02941163E-03,
    -5.65949473E-03,
    -3.49717454E-03,
    -1.64973098E-03,
    -1.78805361E-04,
    9.02154502E-04,
    1.61656283E-03,
    1.99454554E-03,
    2.10371989E-03,
    2.01182542E-03,
    1.78371725E-03,
    1.47640169E-03,
    1.13992507E-03,
    8.23919506E-04,
    5.54620202E-04,
    3.43256425E-04,
    1.56575398E-04,
];

/// Loudness offsets by sampling frequency, then subband (Tables 8.21, 8.22).
const OFFSET4: [[i32; 4]; 4] = [[-1, 0, 0, 0], [-2, 0, 0, 1], [-2, 0, 0, 1], [-2, 0, 0, 1]];
const OFFSET8: [[i32; 8]; 4] = [
    [-2, 0, 0, 0, 0, 0, 0, 1],
    [-3, 0, 0, 0, 0, 0, 1, 2],
    [-4, 0, 0, 0, 0, 0, 1, 2],
    [-4, 0, 0, 0, 0, 0, 1, 2],
];

pub const SYNCWORD: u8 = 0x9C;
const RATES: [u32; 4] = [16_000, 32_000, 44_100, 48_000];

/// The channel modes (§B.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Mono,
    Dual,
    Stereo,
    Joint,
}

/// A frame's header: what it holds and how it was coded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// The sampling frequency, as its two-bit code.
    frequency: usize,
    pub blocks: usize,
    pub mode: Mode,
    /// SNR allocation, rather than loudness.
    snr: bool,
    pub subbands: usize,
    pub bitpool: usize,
}

impl Header {
    /// The header at the start of `data`, if it is one.
    pub fn parse(data: &[u8]) -> Option<Header> {
        let &[sync, b1, bitpool, _crc, ..] = data else {
            return None;
        };
        if sync != SYNCWORD {
            return None;
        }
        let mode = match (b1 >> 2) & 3 {
            0 => Mode::Mono,
            1 => Mode::Dual,
            2 => Mode::Stereo,
            _ => Mode::Joint,
        };
        let header = Header {
            frequency: usize::from(b1 >> 6),
            blocks: 4 * (usize::from((b1 >> 4) & 3) + 1),
            mode,
            snr: b1 & 2 != 0,
            subbands: if b1 & 1 != 0 { 8 } else { 4 },
            bitpool: usize::from(bitpool),
        };
        // The bitpool's limits (§B.5.1).
        let most = header.subbands
            * if header.channels() == 1 || mode == Mode::Dual {
                16
            } else {
                32
            };
        (header.bitpool >= 2 && header.bitpool <= most).then_some(header)
    }

    pub fn rate(&self) -> u32 {
        RATES[self.frequency]
    }

    pub fn channels(&self) -> usize {
        if self.mode == Mode::Mono {
            1
        } else {
            2
        }
    }

    /// The frame's length in octets (§B.5.4).
    pub fn length(&self) -> usize {
        let (m, b, c) = (self.subbands, self.blocks, self.channels());
        4 + (4 * m * c).div_ceil(8)
            + match self.mode {
                Mode::Mono | Mode::Dual => (b * c * self.bitpool).div_ceil(8),
                Mode::Stereo => (b * self.bitpool).div_ceil(8),
                Mode::Joint => (m + b * self.bitpool).div_ceil(8),
            }
    }
}

/// Why a frame did not decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    /// No syncword, or a header no encoder writes.
    NotAFrame,
    /// The frame runs past the data.
    Short,
    /// The CRC over the header and scale factors does not match.
    Crc,
}

/// Bits, most significant first (§B.3: BsMsbf).
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn take(&mut self, n: usize) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            let bit = self
                .data
                .get(self.at / 8)
                .map_or(0, |b| (b >> (7 - self.at % 8)) & 1);
            v = v << 1 | u32::from(bit);
            self.at += 1;
        }
        v
    }
}

/// The CRC-8 of `bits` bits of `data`, most significant first: G(X) = X^8 + X^4 + X^3 + X^2 +
/// 1, starting from 0x0F (§B.6.1.1).
fn crc(data: &[u8], bits: usize) -> u8 {
    let mut crc = 0x0Fu8;
    for i in 0..bits {
        let bit = (data[i / 8] >> (7 - i % 8)) & 1;
        let top = crc >> 7;
        crc <<= 1;
        if top ^ bit != 0 {
            crc ^= 0x1D;
        }
    }
    crc
}

/// The bits each subband's samples were quantised to, for each channel (§B.6.3).
fn allocate(h: &Header, scale: &[[u32; 8]; 2]) -> [[u32; 8]; 2] {
    let m = h.subbands;
    let channels = h.channels();
    let mut bitneed = [[0i32; 8]; 2];
    for ch in 0..channels {
        for sb in 0..m {
            let sf = scale[ch][sb] as i32;
            bitneed[ch][sb] = if h.snr {
                sf
            } else if sf == 0 {
                -5
            } else {
                let offset = if m == 4 {
                    OFFSET4[h.frequency][sb]
                } else {
                    OFFSET8[h.frequency][sb]
                };
                let loudness = sf - offset;
                if loudness > 0 {
                    loudness / 2
                } else {
                    loudness
                }
            };
        }
    }
    // Mono and dual channel share out each channel's bitpool alone; stereo shares one bitpool
    // between both (§B.6.3.1, §B.6.3.2).
    let groups: &[&[usize]] = match h.mode {
        Mode::Mono => &[&[0]],
        Mode::Dual => &[&[0], &[1]],
        Mode::Stereo | Mode::Joint => &[&[0, 1]],
    };
    let bitpool = h.bitpool as i32;
    let mut bits = [[0u32; 8]; 2];
    for &group in groups {
        let max_bitneed = group
            .iter()
            .flat_map(|&ch| bitneed[ch][..m].iter().copied())
            .max()
            .unwrap_or(0)
            .max(0);
        let mut bitslice = max_bitneed + 1;
        let mut bitcount = 0;
        let mut slicecount = 0;
        loop {
            bitslice -= 1;
            bitcount += slicecount;
            slicecount = 0;
            for &ch in group {
                for &need in &bitneed[ch][..m] {
                    if need > bitslice + 1 && need < bitslice + 16 {
                        slicecount += 1;
                    } else if need == bitslice + 1 {
                        slicecount += 2;
                    }
                }
            }
            if bitcount + slicecount >= bitpool {
                break;
            }
        }
        if bitcount + slicecount == bitpool {
            bitcount += slicecount;
            bitslice -= 1;
        }
        for &ch in group {
            for sb in 0..m {
                let need = bitneed[ch][sb];
                bits[ch][sb] = if need < bitslice + 2 {
                    0
                } else {
                    (need - bitslice).min(16) as u32
                };
            }
        }
        // The bits left over go to subbands in order, the channels of a stereo pair in turn:
        // first to those that have some, or are one short of a slice; then one each.
        for sb in 0..m {
            for &ch in group {
                if bitcount >= bitpool {
                    break;
                }
                if (2..16).contains(&bits[ch][sb]) {
                    bits[ch][sb] += 1;
                    bitcount += 1;
                } else if bitneed[ch][sb] == bitslice + 1 && bitpool > bitcount + 1 {
                    bits[ch][sb] = 2;
                    bitcount += 2;
                }
            }
        }
        for (ch, sb) in (0..m).flat_map(|sb| group.iter().map(move |&ch| (ch, sb))) {
            if bitcount >= bitpool {
                break;
            }
            if bits[ch][sb] < 16 {
                bits[ch][sb] += 1;
                bitcount += 1;
            }
        }
    }
    bits
}

/// Decodes a stream of frames, keeping each channel's synthesis filter state between them.
#[derive(Debug, Clone)]
pub struct Decoder {
    /// The synthesis filter's V vector for each channel: 20 × the subbands (§B.6.6).
    v: [[f64; 160]; 2],
    subbands: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Decoder {
            v: [[0.0; 160]; 2],
            subbands: 0,
        }
    }
}

impl Decoder {
    /// Decode the frame at the start of `data`: its header, its length, and its samples,
    /// interleaved by channel.
    pub fn frame(&mut self, data: &[u8]) -> Result<(Header, usize, Vec<i16>), FrameError> {
        let h = Header::parse(data).ok_or(FrameError::NotAFrame)?;
        let len = h.length();
        let frame = data.get(..len).ok_or(FrameError::Short)?;
        let (m, channels) = (h.subbands, h.channels());
        let mut bits = Bits {
            data: frame,
            at: 32,
        };
        let mut join = [false; 8];
        if h.mode == Mode::Joint {
            // One bit for each subband but the last, which is reserved (§B.5.1).
            for j in join.iter_mut().take(m) {
                *j = bits.take(1) == 1;
            }
            join[m - 1] = false;
        }
        let mut scale = [[0u32; 8]; 2];
        for row in scale.iter_mut().take(channels) {
            for sf in row.iter_mut().take(m) {
                *sf = bits.take(4);
            }
        }
        // The CRC covers the header's second and third octets, then the join bits and scale
        // factors.
        let covered = [&frame[1..3], &frame[4..]].concat();
        if crc(&covered, 16 + bits.at - 32) != frame[3] {
            return Err(FrameError::Crc);
        }
        let alloc = allocate(&h, &scale);
        if self.subbands != m {
            // A new subband count starts the filter afresh.
            self.v = [[0.0; 160]; 2];
            self.subbands = m;
        }
        let mut out = vec![0i16; h.blocks * m * channels];
        for blk in 0..h.blocks {
            let mut sample = [[0f64; 8]; 2];
            for ch in 0..channels {
                for sb in 0..m {
                    let b = alloc[ch][sb];
                    let q = bits.take(b as usize);
                    // §B.6.4: levels = 2^bits − 1, scaled by 2^(scale_factor + 1).
                    sample[ch][sb] = if b == 0 {
                        0.0
                    } else {
                        let levels = f64::from((1u32 << b) - 1);
                        f64::from(1u32 << (scale[ch][sb] + 1))
                            * ((f64::from(q) * 2.0 + 1.0) / levels - 1.0)
                    };
                }
            }
            // A joint subband carries the sum and the difference (§B.6.5).
            for sb in 0..m {
                if join[sb] {
                    let (sum, difference) = (sample[0][sb], sample[1][sb]);
                    sample[0][sb] = sum + difference;
                    sample[1][sb] = sum - difference;
                }
            }
            for ch in 0..channels {
                let pcm = self.synthesize(ch, &sample[ch][..m]);
                for (j, s) in pcm.iter().take(m).enumerate() {
                    out[(blk * m + j) * channels + ch] =
                        (*s).round().clamp(-32768.0, 32767.0) as i16;
                }
            }
        }
        Ok((h, len, out))
    }

    /// One block of one channel through the synthesis filterbank: `m` subband samples in, `m`
    /// audio samples out. The polyphase steps of ISO/IEC 11172-3 §2.4.3.2.2, which §B.6.6
    /// refers to, with M subbands and the window D = −M × the prototype.
    fn synthesize(&mut self, ch: usize, s: &[f64]) -> [f64; 8] {
        let m = s.len();
        let v = &mut self.v[ch];
        v.copy_within(0..18 * m, 2 * m);
        let mf = m as f64;
        for (k, vk) in v.iter_mut().take(2 * m).enumerate() {
            *vk = s
                .iter()
                .enumerate()
                .map(|(i, si)| {
                    si * (((i as f64 + 0.5) * (k as f64 + mf / 2.0) * std::f64::consts::PI) / mf)
                        .cos()
                })
                .sum();
        }
        let proto: &[f64] = if m == 4 { &PROTO_4_40 } else { &PROTO_8_80 };
        let mut out = [0f64; 8];
        for (j, o) in out.iter_mut().take(m).enumerate() {
            for i in 0..10 {
                // U takes V in alternating runs: the first M of each 4M, then the last M.
                let u = if i % 2 == 0 {
                    v[i / 2 * 4 * m + j]
                } else {
                    v[i / 2 * 4 * m + 3 * m + j]
                };
                *o += u * proto[i * m + j] * -mf;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames libsbc encoded from two tones, and what libsbc's own decoder made of them.
    fn check(sbc: &[u8], pcm: &[u8], rate: u32, channels: usize) {
        let expected: Vec<i16> = pcm
            .chunks(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        let mut decoder = Decoder::default();
        let mut got = Vec::new();
        let mut at = 0;
        while at < sbc.len() {
            let (h, len, samples) = decoder.frame(&sbc[at..]).expect("a frame");
            assert_eq!((h.rate(), h.channels()), (rate, channels));
            got.extend(samples);
            at += len;
        }
        assert_eq!(got.len(), expected.len());
        // libsbc works in fixed point, so the two differ by rounding, never by more than a few
        // steps in 65536.
        let errors: Vec<i32> = got
            .iter()
            .zip(&expected)
            .map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs())
            .collect();
        let worst = *errors.iter().max().unwrap();
        let mean = errors.iter().sum::<i32>() as f64 / errors.len() as f64;
        assert!(
            worst <= 4 && mean < 1.0,
            "differs from libsbc by up to {worst}, {mean:.2} on average"
        );
    }

    #[test]
    fn joint_stereo_8_subbands_loudness_at_48k() {
        check(
            include_bytes!("testdata/joint48.sbc"),
            include_bytes!("testdata/joint48.pcm"),
            48_000,
            2,
        );
    }

    #[test]
    fn mono_4_subbands_snr_at_16k() {
        check(
            include_bytes!("testdata/mono16.sbc"),
            include_bytes!("testdata/mono16.pcm"),
            16_000,
            1,
        );
    }

    #[test]
    fn stereo_8_subbands_snr_at_44k() {
        check(
            include_bytes!("testdata/stereo44.sbc"),
            include_bytes!("testdata/stereo44.pcm"),
            44_100,
            2,
        );
    }

    #[test]
    fn dual_channel_4_subbands_loudness_at_32k() {
        check(
            include_bytes!("testdata/dual32.sbc"),
            include_bytes!("testdata/dual32.pcm"),
            32_000,
            2,
        );
    }

    #[test]
    fn a_damaged_frame_fails_its_crc() {
        let mut frame = include_bytes!("testdata/joint48.sbc")[..119].to_vec();
        frame[5] ^= 0x10;
        assert_eq!(
            Decoder::default().frame(&frame).unwrap_err(),
            FrameError::Crc
        );
        assert_eq!(
            Decoder::default().frame(&frame[..50]).unwrap_err(),
            FrameError::Short
        );
    }
}
