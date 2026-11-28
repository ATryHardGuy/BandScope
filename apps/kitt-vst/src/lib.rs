use nih_plug::prelude::*;
use nih_plug_egui::{create_egui_editor, egui, EguiState};
use retrowave_dsp::{BandCount, SpectrumAnalyzer};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;

const MAX_BANDS: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Enum)]
enum PluginBandCount {
    #[id = "five"]
    #[name = "5 Bands"]
    Five,
    #[id = "eight"]
    #[name = "8 Bands"]
    Eight,
    #[id = "twelve"]
    #[name = "12 Bands"]
    Twelve,
}

impl PluginBandCount {
    fn to_dsp(self) -> BandCount {
        match self {
            Self::Five => BandCount::Five,
            Self::Eight => BandCount::Eight,
            Self::Twelve => BandCount::Twelve,
        }
    }

    fn from_index(idx: usize) -> Self {
        match idx {
            0 => Self::Five,
            2 => Self::Twelve,
            _ => Self::Eight,
        }
    }

    fn labels(self) -> &'static [&'static str] {
        match self {
            Self::Five => &["Bass", "Low-Mid", "Mid", "High-Mid", "High"],
            Self::Eight => &[
                "Sub", "Bass", "Low-Mid", "Low", "Mid", "High-Mid", "Pres", "Air",
            ],
            Self::Twelve => &[
                "30", "60", "120", "250", "500", "1k", "2k", "4k", "6k", "8k", "12k", "16k",
            ],
        }
    }
}

struct AtomicMeterState {
    levels: [AtomicU32; MAX_BANDS],
    peaks: [AtomicU32; MAX_BANDS],
    active_bands: AtomicUsize,
}

impl Default for AtomicMeterState {
    fn default() -> Self {
        Self {
            levels: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            peaks: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            active_bands: AtomicUsize::new(PluginBandCount::Eight as usize),
        }
    }
}

impl AtomicMeterState {
    fn store(&self, levels: &[f32], peaks: &[f32], band_count: PluginBandCount) {
        let count = levels.len().min(peaks.len()).min(MAX_BANDS);
        self.active_bands.store(band_count as usize, Ordering::Relaxed);
        for i in 0..MAX_BANDS {
            if i < count {
                self.levels[i].store(levels[i].to_bits(), Ordering::Relaxed);
                self.peaks[i].store(peaks[i].to_bits(), Ordering::Relaxed);
            } else {
                self.levels[i].store(0.0_f32.to_bits(), Ordering::Relaxed);
                self.peaks[i].store(0.0_f32.to_bits(), Ordering::Relaxed);
            }
        }
    }

    fn load(&self) -> ([f32; MAX_BANDS], [f32; MAX_BANDS], PluginBandCount) {
        let mut levels = [0.0_f32; MAX_BANDS];
        let mut peaks = [0.0_f32; MAX_BANDS];
        for i in 0..MAX_BANDS {
            levels[i] = f32::from_bits(self.levels[i].load(Ordering::Relaxed));
            peaks[i] = f32::from_bits(self.peaks[i].load(Ordering::Relaxed));
        }
        let bands = PluginBandCount::from_index(self.active_bands.load(Ordering::Relaxed));
        (levels, peaks, bands)
    }
}

struct KittVst {
    params: Arc<KittVstParams>,
    analyzer: SpectrumAnalyzer,
    sample_rate: f32,
    active_bands: PluginBandCount,
    meters: Arc<AtomicMeterState>,
    mixed_buffer: Vec<f32>,
}

#[derive(Params)]
struct KittVstParams {
    #[id = "band_count"]
    band_count: EnumParam<PluginBandCount>,
    #[persist = "editor-state"]
    editor_state: Arc<EguiState>,
}

impl Default for KittVstParams {
    fn default() -> Self {
        Self {
            band_count: EnumParam::new("Bands", PluginBandCount::Eight),
            editor_state: EguiState::from_size(620, 270),
        }
    }
}

impl Default for KittVst {
    fn default() -> Self {
        let sr = 44100.0;
        let bands = PluginBandCount::Eight;
        Self {
            params: Arc::new(KittVstParams::default()),
            analyzer: SpectrumAnalyzer::with_band_count(sr, bands.to_dsp()),
            sample_rate: sr,
            active_bands: bands,
            meters: Arc::new(AtomicMeterState::default()),
            mixed_buffer: Vec::with_capacity(1024),
        }
    }
}

impl Plugin for KittVst {
    const NAME: &'static str = "KITT Visualizer";
    const VENDOR: &'static str = "Retrowave";
    const URL: &'static str = "https://github.com/retrowave";
    const EMAIL: &'static str = "test@example.com";
    const VERSION: &'static str = "0.1.0";
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: std::num::NonZeroU32::new(2),
        main_output_channels: std::num::NonZeroU32::new(2),
        ..AudioIOLayout::const_default()
    }];

    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn initialize(
        &mut self,
        _audio_io_layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        _context: &mut impl InitContext<Self>,
    ) -> bool {
        self.sample_rate = buffer_config.sample_rate;
        self.active_bands = self.params.band_count.value();
        self.analyzer = SpectrumAnalyzer::with_band_count(self.sample_rate, self.active_bands.to_dsp());
        self.meters
            .store(&self.analyzer.levels, &self.analyzer.peaks, self.active_bands);
        self.mixed_buffer.reserve(buffer_config.max_buffer_size as usize);
        true
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        _context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        let desired_bands = self.params.band_count.value();
        if desired_bands != self.active_bands {
            self.active_bands = desired_bands;
            self.analyzer
                .set_band_count(self.sample_rate, self.active_bands.to_dsp());
        }

        let channels = buffer.as_slice();
        let left = &channels[0];
        let right = if channels.len() > 1 { &channels[1] } else { left };

        if self.mixed_buffer.capacity() < left.len() {
            self.mixed_buffer.resize(left.len(), 0.0);
        } else {
            self.mixed_buffer.truncate(0);
        }

        for i in 0..left.len() {
            let l = if left[i].is_finite() { left[i] } else { 0.0 };
            let r = if right[i].is_finite() { right[i] } else { 0.0 };
            self.mixed_buffer.push((l + r) * 0.5);
        }

        self.analyzer.process_block(&self.mixed_buffer);
        self.meters
            .store(&self.analyzer.levels, &self.analyzer.peaks, self.active_bands);
        ProcessStatus::Normal
    }

    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        let meters_ptr = self.meters.clone();
        let params_ptr = self.params.clone();

        create_egui_editor(
            self.params.editor_state.clone(),
            (),
            |_, _| {},
            move |egui_ctx, setter, _state| {
                egui::CentralPanel::default().show(egui_ctx, |ui| {
                    let (levels, peaks, active_bands) = meters_ptr.load();
                    let current_param_bands = params_ptr.band_count.value();
                    let display_bands = if current_param_bands != active_bands {
                        current_param_bands
                    } else {
                        active_bands
                    };

                    ui.heading("KITT Master Visualizer");

                    ui.horizontal(|ui| {
                        ui.label("Bands:");
                        for band in [
                            PluginBandCount::Five,
                            PluginBandCount::Eight,
                            PluginBandCount::Twelve,
                        ] {
                            let label = match band {
                                PluginBandCount::Five => "5",
                                PluginBandCount::Eight => "8",
                                PluginBandCount::Twelve => "12",
                            };
                            if ui.selectable_label(current_param_bands == band, label).clicked() {
                                setter.begin_set_parameter(&params_ptr.band_count);
                                setter.set_parameter(&params_ptr.band_count, band);
                                setter.end_set_parameter(&params_ptr.band_count);
                            }
                        }
                    });

                    ui.separator();

                    let count = display_bands.to_dsp().len();
                    let labels = display_bands.labels();
                    let bar_width = match display_bands {
                        PluginBandCount::Five => 58.0,
                        PluginBandCount::Eight => 38.0,
                        PluginBandCount::Twelve => 32.0,
                    };

                    ui.horizontal(|ui| {
                        for i in 0..count {
                            ui.vertical(|ui| {
                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(bar_width, 150.0),
                                    egui::Sense::hover(),
                                );

                                // Main bar (-48 dBFS to 0 dBFS)
                                let norm_level =
                                    SpectrumAnalyzer::level_to_norm_db(levels[i], -48.0, 0.0);
                                let height = norm_level * 150.0;
                                let bar_rect = egui::Rect::from_min_max(
                                    egui::pos2(rect.min.x, rect.max.y - height),
                                    egui::pos2(rect.max.x, rect.max.y),
                                );
                                ui.painter()
                                    .rect_filled(bar_rect, 2.0, egui::Color32::RED);

                                // Peak hold line
                                let norm_peak =
                                    SpectrumAnalyzer::level_to_norm_db(peaks[i], -48.0, 0.0);
                                let peak_height = norm_peak * 150.0;
                                if peak_height > height {
                                    let peak_rect = egui::Rect::from_min_max(
                                        egui::pos2(rect.min.x, rect.max.y - peak_height - 4.0),
                                        egui::pos2(rect.max.x, rect.max.y - peak_height),
                                    );
                                    ui.painter().rect_filled(
                                        peak_rect,
                                        0.0,
                                        egui::Color32::YELLOW,
                                    );
                                }

                                // Border
                                ui.painter().rect_stroke(
                                    rect,
                                    2.0,
                                    egui::Stroke::new(1.0_f32, egui::Color32::DARK_GRAY),
                                    egui::StrokeKind::Inside,
                                );

                                ui.small(labels[i]);
                            });
                        }
                    });
                });
            },
        )
    }
}

impl ClapPlugin for KittVst {
    const CLAP_ID: &'static str = "com.retrowave.kitt-vst";
    const CLAP_DESCRIPTION: Option<&'static str> = Some("Multi-Band Mastering Visualizer");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] =
        &[ClapFeature::AudioEffect, ClapFeature::Analyzer];
}

impl Vst3Plugin for KittVst {
    const VST3_CLASS_ID: [u8; 16] = *b"KITTVSTVisualzrX";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Analyzer];
}

nih_export_clap!(KittVst);
nih_export_vst3!(KittVst);