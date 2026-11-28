#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BandCount {
    Five = 5,
    Eight = 8,
    Twelve = 12,
}

impl BandCount {
    pub fn len(self) -> usize {
        self as usize
    }

    pub fn labels(self) -> &'static [&'static str] {
        match self {
            Self::Five => &["Bass", "Low-Mid", "Mid", "High-Mid", "High"],
            Self::Eight => &[
                "Sub", "Bass", "Low-Mid", "Low", "Mid", "High-Mid", "Pres", "Air",
            ],
            Self::Twelve => &[
                "Sub 30", "Bass 60", "Low 120", "Warm 250", "LoMid 500", "Mid 1k",
                "UpMid 2k", "Pres 4k", "Bril 6k", "Treble 8k", "Air 12k", "Top 16k",
            ],
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Biquad {
    pub fn new_lowpass(cutoff_hz: f32, sample_rate: f32) -> Self {
        let omega = 2.0 * core::f32::consts::PI * cutoff_hz / sample_rate;
        let alpha = omega.sin() / (2.0 * 0.707);
        let cos_omega = omega.cos();
        let b0 = (1.0 - cos_omega) / 2.0;
        let b1 = 1.0 - cos_omega;
        let b2 = (1.0 - cos_omega) / 2.0;
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cos_omega;
        let a2 = 1.0 - alpha;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    pub fn new_highpass(cutoff_hz: f32, sample_rate: f32) -> Self {
        let omega = 2.0 * core::f32::consts::PI * cutoff_hz / sample_rate;
        let alpha = omega.sin() / (2.0 * 0.707);
        let cos_omega = omega.cos();
        let b0 = (1.0 + cos_omega) / 2.0;
        let b1 = -(1.0 + cos_omega);
        let b2 = (1.0 + cos_omega) / 2.0;
        let a0 = 1.0 + alpha;
        let a1 = -2.0 * cos_omega;
        let a2 = 1.0 - alpha;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    pub fn process(&mut self, input: f32) -> f32 {
        let output = self.b0 * input + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = input;
        self.y2 = self.y1;
        self.y1 = output;
        output
    }
}

#[derive(Debug, Clone, Copy)]
struct BandFilter {
    hp1: Option<Biquad>,
    hp2: Option<Biquad>,
    lp1: Option<Biquad>,
    lp2: Option<Biquad>,
}

impl BandFilter {
    fn new(hp_hz: Option<f32>, lp_hz: Option<f32>, sr: f32) -> Self {
        Self {
            hp1: hp_hz.map(|f| Biquad::new_highpass(f, sr)),
            hp2: hp_hz.map(|f| Biquad::new_highpass(f, sr)),
            lp1: lp_hz.map(|f| Biquad::new_lowpass(f, sr)),
            lp2: lp_hz.map(|f| Biquad::new_lowpass(f, sr)),
        }
    }

    fn process(&mut self, input: f32) -> f32 {
        let mut signal = input;
        if let Some(ref mut f) = self.hp1 {
            signal = f.process(signal);
        }
        if let Some(ref mut f) = self.hp2 {
            signal = f.process(signal);
        }
        if let Some(ref mut f) = self.lp1 {
            signal = f.process(signal);
        }
        if let Some(ref mut f) = self.lp2 {
            signal = f.process(signal);
        }
        signal
    }
}

fn build_bands(count: BandCount, sr: f32) -> Vec<BandFilter> {
    let edges: &[(Option<f32>, Option<f32>)] = match count {
        BandCount::Five => &[
            (None, Some(140.0)),
            (Some(140.0), Some(500.0)),
            (Some(500.0), Some(2000.0)),
            (Some(2000.0), Some(6000.0)),
            (Some(6000.0), None),
        ],
        BandCount::Eight => &[
            (None, Some(85.0)),
            (Some(85.0), Some(177.0)),
            (Some(177.0), Some(354.0)),
            (Some(354.0), Some(707.0)),
            (Some(707.0), Some(1414.0)),
            (Some(1414.0), Some(2828.0)),
            (Some(2828.0), Some(5657.0)),
            (Some(5657.0), None),
        ],
        BandCount::Twelve => &[
            (None, Some(45.0)),
            (Some(45.0), Some(90.0)),
            (Some(90.0), Some(180.0)),
            (Some(180.0), Some(360.0)),
            (Some(360.0), Some(720.0)),
            (Some(720.0), Some(1450.0)),
            (Some(1450.0), Some(2900.0)),
            (Some(2900.0), Some(5000.0)),
            (Some(5000.0), Some(7000.0)),
            (Some(7000.0), Some(10000.0)),
            (Some(10000.0), Some(14000.0)),
            (Some(14000.0), None),
        ],
    };

    edges
        .iter()
        .map(|&(hp, lp)| BandFilter::new(hp, lp, sr))
        .collect()
}

pub struct SpectrumAnalyzer {
    band_count: BandCount,
    bands: Vec<BandFilter>,
    pub levels: Vec<f32>,
    pub peaks: Vec<f32>,
}

impl SpectrumAnalyzer {
    pub fn new(sample_rate: f32) -> Self {
        Self::with_band_count(sample_rate, BandCount::Eight)
    }

    pub fn with_band_count(sample_rate: f32, band_count: BandCount) -> Self {
        let sr = if sample_rate > 0.0 && sample_rate.is_finite() {
            sample_rate
        } else {
            44100.0
        };
        let n = band_count.len();
        Self {
            band_count,
            bands: build_bands(band_count, sr),
            levels: vec![0.0; n],
            peaks: vec![0.0; n],
        }
    }

    pub fn band_count(&self) -> BandCount {
        self.band_count
    }

    pub fn set_band_count(&mut self, sample_rate: f32, band_count: BandCount) {
        *self = Self::with_band_count(sample_rate, band_count);
    }

    pub fn level_to_norm_db(level: f32, floor_db: f32, ceiling_db: f32) -> f32 {
        if !level.is_finite() || level <= 1e-9 || ceiling_db <= floor_db {
            return 0.0;
        }
        let db = 20.0 * level.log10();
        ((db - floor_db) / (ceiling_db - floor_db)).clamp(0.0, 1.0)
    }

    pub fn process_block(&mut self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }

        let n = self.bands.len();
        let mut sums = vec![0.0_f32; n];
        for &sample in samples {
            let clean_sample = if sample.is_finite() { sample } else { 0.0 };
            for (i, band) in self.bands.iter_mut().enumerate() {
                let filtered = band.process(clean_sample);
                if filtered.is_finite() {
                    sums[i] += filtered * filtered;
                }
            }
        }

        let len = samples.len() as f32;

        for i in 0..n {
            let rms = (sums[i] / len).sqrt();
            let new_level = if rms.is_finite() { rms } else { 0.0 };

            let coeff = if new_level > self.levels[i] { 0.6 } else { 0.1 };
            self.levels[i] = self.levels[i] + (new_level - self.levels[i]) * coeff;

            if self.levels[i] > self.peaks[i] {
                self.peaks[i] = self.levels[i];
            } else {
                self.peaks[i] *= 0.95;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_wave(freq_hz: f32, sample_rate: f32, num_samples: usize) -> [f32; 512] {
        let mut buf = [0.0_f32; 512];
        let count = num_samples.min(buf.len());
        for (n, item) in buf.iter_mut().enumerate().take(count) {
            let phase = 2.0 * core::f32::consts::PI * freq_hz * (n as f32) / sample_rate;
            *item = 0.5 * phase.sin();
        }
        buf
    }

    #[test]
    fn empty_slice_does_not_produce_nan_or_inf() {
        let mut analyzer = SpectrumAnalyzer::new(44100.0);
        analyzer.process_block(&[]);

        for i in 0..8 {
            assert!(analyzer.levels[i].is_finite(), "level {i} not finite");
            assert!(analyzer.peaks[i].is_finite(), "peak {i} not finite");
            assert_eq!(analyzer.levels[i], 0.0);
            assert_eq!(analyzer.peaks[i], 0.0);
        }
    }

    #[test]
    fn non_finite_inputs_are_sanitized() {
        let mut analyzer = SpectrumAnalyzer::new(44100.0);
        let bad = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.25];
        analyzer.process_block(&bad);

        for i in 0..8 {
            assert!(analyzer.levels[i].is_finite());
            assert!(analyzer.peaks[i].is_finite());
        }
    }

    #[test]
    fn low_frequency_tone_drives_low_band_more_than_high_band() {
        let sr = 44100.0;
        let mut analyzer = SpectrumAnalyzer::new(sr);
        let tone_60hz = sine_wave(60.0, sr, 512);

        for _ in 0..10 {
            analyzer.process_block(&tone_60hz);
        }

        assert!(
            analyzer.levels[0] > analyzer.levels[7],
            "60 Hz tone should drive band 0 ({}) higher than band 7 ({})",
            analyzer.levels[0],
            analyzer.levels[7]
        );
    }

    #[test]
    fn tone_250hz_peaks_in_250hz_band_over_far_bands() {
        let sr = 44100.0;
        let mut analyzer = SpectrumAnalyzer::new(sr);
        let tone_250hz = sine_wave(250.0, sr, 512);

        for _ in 0..20 {
            analyzer.process_block(&tone_250hz);
        }

        assert!(
            analyzer.levels[2] > analyzer.levels[0] && analyzer.levels[2] > analyzer.levels[6],
            "250 Hz tone should peak in band 2 ({}) above band 0 ({}) and band 6 ({})",
            analyzer.levels[2],
            analyzer.levels[0],
            analyzer.levels[6]
        );
    }

    #[test]
    fn supports_five_and_twelve_bands() {
        let sr = 44100.0;
        let tone_1khz = sine_wave(1000.0, sr, 512);

        let mut five = SpectrumAnalyzer::with_band_count(sr, BandCount::Five);
        for _ in 0..15 {
            five.process_block(&tone_1khz);
        }
        assert_eq!(five.levels.len(), 5);
        assert!(five.levels[2] > five.levels[0]);

        let mut twelve = SpectrumAnalyzer::with_band_count(sr, BandCount::Twelve);
        for _ in 0..15 {
            twelve.process_block(&tone_1khz);
        }
        assert_eq!(twelve.levels.len(), 12);
        assert!(twelve.levels[5] > twelve.levels[0]);
    }
}