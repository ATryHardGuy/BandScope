use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use eframe::egui;
use retrowave_dsp::{BandCount, SpectrumAnalyzer};
use rtrb::{Consumer, Producer, RingBuffer};
use std::f32::consts::PI;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const MAX_BANDS: usize = 12;
const LIVE_RING_CAPACITY: usize = 16384;
const FILE_RING_CAPACITY: usize = 65536;
const MAX_DB_CEILING: f32 = 0.0;
const CLIP_LATCH_DB: f32 = -0.5;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SignalMode {
    Off = 0,
    Hz60 = 1,
    Hz250 = 2,
    Hz1000 = 3,
    Hz4000 = 4,
    Noise = 5,
    LiveInput = 6,
    AudioFile = 7,
}

impl SignalMode {
    fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::Hz60,
            2 => Self::Hz250,
            3 => Self::Hz1000,
            4 => Self::Hz4000,
            5 => Self::Noise,
            6 => Self::LiveInput,
            7 => Self::AudioFile,
            _ => Self::Off,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Hz60 => "60 Hz",
            Self::Hz250 => "250 Hz",
            Self::Hz1000 => "1 kHz",
            Self::Hz4000 => "4 kHz",
            Self::Noise => "White Noise",
            Self::LiveInput => "Live Input",
            Self::AudioFile => "Audio File",
        }
    }

    fn freq_hz(self) -> Option<f32> {
        match self {
            Self::Hz60 => Some(60.0),
            Self::Hz250 => Some(250.0),
            Self::Hz1000 => Some(1000.0),
            Self::Hz4000 => Some(4000.0),
            Self::Off | Self::Noise | Self::LiveInput | Self::AudioFile => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MeterOrientation {
    Vertical = 0,
    Horizontal = 1,
}

impl MeterOrientation {
    fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::Horizontal,
            _ => Self::Vertical,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Vertical => "Vertical",
            Self::Horizontal => "Horizontal",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DbFloor {
    Minus48 = 0,
    Minus60 = 1,
}

impl DbFloor {
    fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::Minus60,
            _ => Self::Minus48,
        }
    }

    fn min_db(self) -> f32 {
        match self {
            Self::Minus48 => -48.0,
            Self::Minus60 => -60.0,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Minus48 => "-48 dB",
            Self::Minus60 => "-60 dB",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WeightingMode {
    Flat = 0,
    TiltPlus3Db = 1,
}

impl WeightingMode {
    fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::TiltPlus3Db,
            _ => Self::Flat,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Flat => "Flat",
            Self::TiltPlus3Db => "+3dB/oct Tilt",
        }
    }

    fn band_gain_linear(self, band_idx: usize, band_count: usize) -> f32 {
        match self {
            Self::Flat => 1.0_f32,
            Self::TiltPlus3Db => {
                if band_count <= 1 {
                    return 1.0_f32;
                }
                let norm = band_idx as f32 / (band_count - 1) as f32;
                let db_offset = -3.0_f32 + norm * 6.0_f32;
                10.0_f32.powf(db_offset / 20.0_f32)
            }
        }
    }
}

fn band_count_from_index(idx: usize) -> BandCount {
    match idx {
        5 => BandCount::Five,
        12 => BandCount::Twelve,
        _ => BandCount::Eight,
    }
}

fn level_to_db_value(level: f32, min_db: f32) -> f32 {
    let floor_linear = 10.0_f32.powf(min_db / 20.0).max(1e-7);
    if !level.is_finite() || level <= floor_linear {
        min_db
    } else {
        (20.0 * level.log10()).clamp(min_db, MAX_DB_CEILING)
    }
}

fn level_to_db_string(level: f32, min_db: f32) -> String {
    let val = level_to_db_value(level, min_db);
    let clean = if val.abs() < 0.05 { 0.0 } else { val };
    format!("{clean:.0} dB")
}

fn format_mm_ss(seconds: f32) -> String {
    let total_secs = if seconds.is_finite() && seconds > 0.0 {
        seconds.floor() as u64
    } else {
        0
    };
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}")
}

fn segment_color(frac: f32, is_clip_zone: bool) -> egui::Color32 {
    if is_clip_zone || frac >= 0.94 {
        egui::Color32::from_rgb(255, 82, 56)
    } else if frac >= 0.81 {
        egui::Color32::from_rgb(248, 172, 32)
    } else if frac >= 0.50 {
        egui::Color32::from_rgb(214, 48, 38)
    } else {
        egui::Color32::from_rgb(122, 20, 24)
    }
}

fn update_auto_gain_trim(samples: &[f32], current_trim: f32) -> f32 {
    if samples.is_empty() {
        return current_trim;
    }
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
    if rms > 1e-4 {
        let target_rms = 0.12_f32;
        let desired_trim = (target_rms / rms).clamp(0.25, 6.0);
        current_trim + (desired_trim - current_trim) * 0.08
    } else {
        current_trim
    }
}

fn pick_audio_file_native() -> Option<PathBuf> {
    let script = r#"
        set chosenFile to choose file with prompt "Select a WAV or MP3 audio file" of type {"wav", "mp3", "public.audio"}
        POSIX path of chosenFile
    "#;
    let output = Command::new("osascript").arg("-e").arg(script).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let path_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if path_str.is_empty() {
        None
    } else {
        Some(PathBuf::from(path_str))
    }
}

fn apply_pro_style(ctx: &egui::Context, compact: bool) {
    let mut style = (*ctx.style()).clone();

    style.text_styles.insert(
        egui::TextStyle::Heading,
        egui::FontId::proportional(if compact { 15.0 } else { 17.0 }),
    );
    style.text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::proportional(if compact { 11.5 } else { 12.5 }),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::proportional(if compact { 11.0 } else { 12.0 }),
    );
    style.text_styles.insert(
        egui::TextStyle::Monospace,
        egui::FontId::monospace(if compact { 10.5 } else { 11.5 }),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        egui::FontId::proportional(if compact { 10.0 } else { 11.0 }),
    );

    style.visuals.dark_mode = true;
    style.visuals.panel_fill = egui::Color32::from_rgb(20, 22, 27);
    style.visuals.window_fill = egui::Color32::from_rgb(20, 22, 27);
    style.visuals.extreme_bg_color = egui::Color32::from_rgb(13, 15, 19);
    style.visuals.faint_bg_color = egui::Color32::from_rgb(27, 30, 36);

    style.visuals.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(26, 29, 35);
    style.visuals.widgets.noninteractive.bg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(48, 53, 62));
    style.visuals.widgets.noninteractive.fg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(205, 210, 220));

    style.visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(33, 37, 45);
    style.visuals.widgets.inactive.bg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(62, 68, 80));
    style.visuals.widgets.inactive.fg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(220, 224, 232));

    style.visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(46, 52, 64);
    style.visuals.widgets.hovered.bg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(110, 175, 235));
    style.visuals.widgets.hovered.fg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::WHITE);

    style.visuals.widgets.active.bg_fill = egui::Color32::from_rgb(42, 96, 156);
    style.visuals.widgets.active.bg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(130, 195, 255));
    style.visuals.widgets.active.fg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::WHITE);

    style.visuals.selection.bg_fill = egui::Color32::from_rgb(42, 96, 156);
    style.visuals.selection.stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(140, 205, 255));

    ctx.set_style(style);
}

#[derive(Clone)]
struct DecodedTrack {
    path: PathBuf,
    sample_rate: f32,
    samples: Vec<f32>,
}

fn decode_wav_mono(path: &Path) -> Result<DecodedTrack, String> {
    let file = File::open(path).map_err(|e| format!("Invalid path / cannot open WAV: {e}"))?;
    let mut reader = BufReader::new(file);

    let mut riff_header = [0_u8; 12];
    reader
        .read_exact(&mut riff_header)
        .map_err(|e| format!("Unsupported/corrupt WAV header: {e}"))?;
    if &riff_header[0..4] != b"RIFF" || &riff_header[8..12] != b"WAVE" {
        return Err("Unsupported WAV container (missing RIFF/WAVE header)".to_string());
    }

    let mut audio_format: Option<u16> = None;
    let mut channels: Option<u16> = None;
    let mut sample_rate: Option<u32> = None;
    let mut bits_per_sample: Option<u16> = None;
    let mut pcm_data: Option<Vec<u8>> = None;

    loop {
        let mut chunk_hdr = [0_u8; 8];
        match reader.read_exact(&mut chunk_hdr) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(format!("Corrupt WAV chunk while reading: {e}")),
        }

        let chunk_id = &chunk_hdr[0..4];
        let chunk_size =
            u32::from_le_bytes([chunk_hdr[4], chunk_hdr[5], chunk_hdr[6], chunk_hdr[7]]) as u64;

        if chunk_id == b"fmt " {
            if chunk_size < 16 {
                return Err("Unsupported WAV fmt chunk (too short)".to_string());
            }
            let mut fmt_buf = vec![0_u8; chunk_size as usize];
            reader
                .read_exact(&mut fmt_buf)
                .map_err(|e| format!("Failed reading WAV fmt chunk: {e}"))?;
            audio_format = Some(u16::from_le_bytes([fmt_buf[0], fmt_buf[1]]));
            channels = Some(u16::from_le_bytes([fmt_buf[2], fmt_buf[3]]));
            sample_rate = Some(u32::from_le_bytes([
                fmt_buf[4], fmt_buf[5], fmt_buf[6], fmt_buf[7],
            ]));
            bits_per_sample = Some(u16::from_le_bytes([fmt_buf[14], fmt_buf[15]]));
        } else if chunk_id == b"data" {
            let mut data_buf = vec![0_u8; chunk_size as usize];
            reader
                .read_exact(&mut data_buf)
                .map_err(|e| format!("Failed reading WAV data chunk: {e}"))?;
            pcm_data = Some(data_buf);
        } else {
            reader
                .seek(SeekFrom::Current(chunk_size as i64))
                .map_err(|e| format!("Failed seeking WAV chunk: {e}"))?;
        }

        if chunk_size % 2 == 1 {
            let _ = reader.seek(SeekFrom::Current(1));
        }
    }

    let fmt_code = audio_format.ok_or_else(|| "Unsupported WAV: missing fmt chunk".to_string())?;
    let ch = channels
        .ok_or_else(|| "Unsupported WAV: missing channel count".to_string())?
        .max(1) as usize;
    let sr = sample_rate.ok_or_else(|| "Unsupported WAV: missing sample rate".to_string())? as f32;
    let bps = bits_per_sample.ok_or_else(|| "Unsupported WAV: missing bit depth".to_string())?;
    let raw = pcm_data.ok_or_else(|| "Unsupported WAV: missing data chunk".to_string())?;

    let mut mono = Vec::new();
    match (fmt_code, bps) {
        (1, 8) => {
            for frame in raw.chunks(ch) {
                if frame.len() < ch {
                    break;
                }
                let mut sum = 0.0_f32;
                for &b in frame {
                    sum += (b as f32 - 128.0) / 128.0;
                }
                mono.push(sum / ch as f32);
            }
        }
        (1, 16) => {
            let bytes_per_sample = 2_usize;
            for frame in raw.chunks(ch * bytes_per_sample) {
                if frame.len() < ch * bytes_per_sample {
                    break;
                }
                let mut sum = 0.0_f32;
                for c in 0..ch {
                    let idx = c * 2;
                    let s = i16::from_le_bytes([frame[idx], frame[idx + 1]]) as f32 / 32768.0;
                    sum += s;
                }
                mono.push(sum / ch as f32);
            }
        }
        (1, 24) => {
            let bytes_per_sample = 3_usize;
            for frame in raw.chunks(ch * bytes_per_sample) {
                if frame.len() < ch * bytes_per_sample {
                    break;
                }
                let mut sum = 0.0_f32;
                for c in 0..ch {
                    let idx = c * 3;
                    let sign = if frame[idx + 2] & 0x80 != 0 {
                        0xFF_u32
                    } else {
                        0_u32
                    };
                    let val = ((sign << 24)
                        | ((frame[idx + 2] as u32) << 16)
                        | ((frame[idx + 1] as u32) << 8)
                        | (frame[idx] as u32)) as i32;
                    sum += (val as f32) / 8_388_608.0;
                }
                mono.push(sum / ch as f32);
            }
        }
        (1, 32) => {
            let bytes_per_sample = 4_usize;
            for frame in raw.chunks(ch * bytes_per_sample) {
                if frame.len() < ch * bytes_per_sample {
                    break;
                }
                let mut sum = 0.0_f32;
                for c in 0..ch {
                    let idx = c * 4;
                    let val = i32::from_le_bytes([
                        frame[idx],
                        frame[idx + 1],
                        frame[idx + 2],
                        frame[idx + 3],
                    ]);
                    sum += (val as f32) / 2_147_483_648.0;
                }
                mono.push(sum / ch as f32);
            }
        }
        (3, 32) => {
            let bytes_per_sample = 4_usize;
            for frame in raw.chunks(ch * bytes_per_sample) {
                if frame.len() < ch * bytes_per_sample {
                    break;
                }
                let mut sum = 0.0_f32;
                for c in 0..ch {
                    let idx = c * 4;
                    let s = f32::from_le_bytes([
                        frame[idx],
                        frame[idx + 1],
                        frame[idx + 2],
                        frame[idx + 3],
                    ]);
                    sum += if s.is_finite() { s } else { 0.0 };
                }
                mono.push(sum / ch as f32);
            }
        }
        _ => {
            return Err(format!(
                "Unsupported WAV codec/bit-depth (format={fmt_code}, {bps}-bit). Use 8/16/24/32-bit PCM or 32-bit float."
            ));
        }
    }

    if mono.is_empty() {
        return Err("WAV file contains no decodable audio frames".to_string());
    }

    Ok(DecodedTrack {
        path: path.to_path_buf(),
        sample_rate: sr,
        samples: mono,
    })
}

fn decode_mp3_mono(path: &Path) -> Result<DecodedTrack, String> {
    let file = File::open(path).map_err(|e| format!("Invalid path / cannot open MP3: {e}"))?;
    let mut reader = nanomp3::Reader::<_, f32>::new(BufReader::new(file))
        .map_err(|e| format!("Unsupported or invalid MP3 stream: {e:?}"))?;

    let channels: usize = match reader.channels() {
        Some(nanomp3::Channels::Mono) => 1,
        Some(_) => 2,
        None => 1,
    };
    let sample_rate = reader.sample_rate().max(1) as f32;
    let mut interleaved = Vec::new();
    let mut chunk = vec![0.0_f32; 4096 * channels];

    loop {
        let read_samples = reader
            .read(&mut chunk)
            .map_err(|e| format!("Unsupported/corrupt MP3 frame data: {e:?}"))?;
        if read_samples == 0 {
            break;
        }
        interleaved.extend_from_slice(&chunk[..read_samples]);
    }

    if interleaved.is_empty() {
        return Err("MP3 file contains no decoded audio samples".to_string());
    }

    let mut mono = Vec::with_capacity(interleaved.len() / channels);
    for frame in interleaved.chunks(channels) {
        if frame.len() < channels {
            break;
        }
        let mut sum = 0.0_f32;
        for &s in frame {
            sum += if s.is_finite() { s } else { 0.0 };
        }
        mono.push(sum / channels as f32);
    }

    if mono.is_empty() {
        return Err("MP3 file contains no mono frames".to_string());
    }

    Ok(DecodedTrack {
        path: path.to_path_buf(),
        sample_rate,
        samples: mono,
    })
}

fn load_audio_file_mono(path: &Path) -> Result<DecodedTrack, String> {
    if !path.exists() {
        return Err(format!("Invalid path: file not found at {}", path.display()));
    }
    if path.is_dir() {
        return Err(format!(
            "Invalid path: '{}' is a directory, not a file",
            path.display()
        ));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "wav" => decode_wav_mono(path),
        "mp3" => decode_mp3_mono(path),
        "" => Err("Unsupported file: missing extension (expected .wav or .mp3)".to_string()),
        _ => Err(format!(
            "Unsupported codec/extension '.{ext}' (supported: .wav, .mp3)"
        )),
    }
}

fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    let mut names = Vec::new();
    if let Ok(devices) = host.input_devices() {
        for dev in devices {
            if let Ok(name) = dev.name() {
                if !name.trim().is_empty() && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    names
}

struct SharedState {
    mode: AtomicUsize,
    band_count: AtomicUsize,
    orientation: AtomicUsize,
    db_floor: AtomicUsize,
    weighting: AtomicUsize,
    compact_ui: AtomicBool,
    auto_gain: AtomicBool,
    auto_gain_trim_bits: AtomicU32,
    gain_bits: AtomicU32,
    attack_ms_bits: AtomicU32,
    release_ms_bits: AtomicU32,
    peak_decay_db_per_sec_bits: AtomicU32,
    levels: [AtomicU32; MAX_BANDS],
    peaks: [AtomicU32; MAX_BANDS],
    held_peaks: [AtomicU32; MAX_BANDS],
    clip_latched: [AtomicBool; MAX_BANDS],
    ref_levels: [AtomicU32; MAX_BANDS],
    has_ref: AtomicBool,
    show_ref: AtomicBool,
    hold_peaks: AtomicBool,
    reset_peaks_flag: AtomicBool,
    clear_band_idx: AtomicUsize,
    running: AtomicBool,
    file_paused: AtomicBool,
    file_loop: AtomicBool,
    file_finished_no_loop: AtomicBool,
    reload_file_flag: AtomicBool,
    seek_norm_bits: AtomicU32,
    seek_request_flag: AtomicBool,
    playback_pos_sec_bits: AtomicU32,
    track_duration_sec_bits: AtomicU32,
    selected_input_device: Mutex<Option<String>>,
    restart_live_input_flag: AtomicBool,
    file_path: Mutex<String>,
    input_status: Mutex<String>,
    file_status: Mutex<String>,
    loaded_track: Mutex<Option<Arc<DecodedTrack>>>,
    track_tx: Mutex<Option<Producer<Arc<DecodedTrack>>>>,
}

impl SharedState {
    fn new(track_tx: Producer<Arc<DecodedTrack>>) -> Self {
        Self {
            mode: AtomicUsize::new(SignalMode::Hz250 as usize),
            band_count: AtomicUsize::new(BandCount::Eight as usize),
            orientation: AtomicUsize::new(MeterOrientation::Vertical as usize),
            db_floor: AtomicUsize::new(DbFloor::Minus48 as usize),
            weighting: AtomicUsize::new(WeightingMode::Flat as usize),
            compact_ui: AtomicBool::new(false),
            auto_gain: AtomicBool::new(false),
            auto_gain_trim_bits: AtomicU32::new(1.0_f32.to_bits()),
            gain_bits: AtomicU32::new(0.5_f32.to_bits()),
            attack_ms_bits: AtomicU32::new(15.0_f32.to_bits()),
            release_ms_bits: AtomicU32::new(180.0_f32.to_bits()),
            peak_decay_db_per_sec_bits: AtomicU32::new(12.0_f32.to_bits()),
            levels: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            peaks: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            held_peaks: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            clip_latched: std::array::from_fn(|_| AtomicBool::new(false)),
            ref_levels: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            has_ref: AtomicBool::new(false),
            show_ref: AtomicBool::new(true),
            hold_peaks: AtomicBool::new(false),
            reset_peaks_flag: AtomicBool::new(false),
            clear_band_idx: AtomicUsize::new(usize::MAX),
            running: AtomicBool::new(true),
            file_paused: AtomicBool::new(false),
            file_loop: AtomicBool::new(true),
            file_finished_no_loop: AtomicBool::new(false),
            reload_file_flag: AtomicBool::new(false),
            seek_norm_bits: AtomicU32::new(0.0_f32.to_bits()),
            seek_request_flag: AtomicBool::new(false),
            playback_pos_sec_bits: AtomicU32::new(0.0_f32.to_bits()),
            track_duration_sec_bits: AtomicU32::new(0.0_f32.to_bits()),
            selected_input_device: Mutex::new(None),
            restart_live_input_flag: AtomicBool::new(false),
            file_path: Mutex::new(String::new()),
            input_status: Mutex::new(String::from("Generator ready")),
            file_status: Mutex::new(String::from(
                "No audio file loaded (drop .wav/.mp3, Browse, or enter path)",
            )),
            loaded_track: Mutex::new(None),
            track_tx: Mutex::new(Some(track_tx)),
        }
    }

    fn set_selected_input_device(&self, dev: Option<String>) {
        if let Ok(mut guard) = self.selected_input_device.lock() {
            *guard = dev;
        }
        self.restart_live_input_flag.store(true, Ordering::Release);
    }

    fn selected_input_device(&self) -> Option<String> {
        self.selected_input_device
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    fn set_mode(&self, mode: SignalMode) {
        self.mode.store(mode as usize, Ordering::Relaxed);
    }

    fn mode(&self) -> SignalMode {
        SignalMode::from_index(self.mode.load(Ordering::Relaxed))
    }

    fn set_band_count(&self, count: BandCount) {
        self.band_count.store(count as usize, Ordering::Relaxed);
    }

    fn band_count(&self) -> BandCount {
        band_count_from_index(self.band_count.load(Ordering::Relaxed))
    }

    fn set_orientation(&self, orientation: MeterOrientation) {
        self.orientation
            .store(orientation as usize, Ordering::Relaxed);
    }

    fn orientation(&self) -> MeterOrientation {
        MeterOrientation::from_index(self.orientation.load(Ordering::Relaxed))
    }

    fn set_db_floor(&self, floor: DbFloor) {
        self.db_floor.store(floor as usize, Ordering::Relaxed);
    }

    fn db_floor(&self) -> DbFloor {
        DbFloor::from_index(self.db_floor.load(Ordering::Relaxed))
    }

    fn set_weighting(&self, weighting: WeightingMode) {
        self.weighting.store(weighting as usize, Ordering::Relaxed);
    }

    fn weighting(&self) -> WeightingMode {
        WeightingMode::from_index(self.weighting.load(Ordering::Relaxed))
    }

    fn set_gain(&self, gain: f32) {
        self.gain_bits.store(gain.to_bits(), Ordering::Relaxed);
    }

    fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Relaxed))
    }

    fn set_auto_gain_trim(&self, trim: f32) {
        self.auto_gain_trim_bits
            .store(trim.clamp(0.1, 8.0).to_bits(), Ordering::Relaxed);
    }

    fn auto_gain_trim(&self) -> f32 {
        f32::from_bits(self.auto_gain_trim_bits.load(Ordering::Relaxed))
    }

    fn set_attack_ms(&self, ms: f32) {
        self.attack_ms_bits
            .store(ms.clamp(1.0, 200.0).to_bits(), Ordering::Relaxed);
    }

    fn attack_ms(&self) -> f32 {
        f32::from_bits(self.attack_ms_bits.load(Ordering::Relaxed))
    }

    fn set_release_ms(&self, ms: f32) {
        self.release_ms_bits
            .store(ms.clamp(20.0, 1000.0).to_bits(), Ordering::Relaxed);
    }

    fn release_ms(&self) -> f32 {
        f32::from_bits(self.release_ms_bits.load(Ordering::Relaxed))
    }

    fn set_peak_decay_db_per_sec(&self, rate: f32) {
        self.peak_decay_db_per_sec_bits
            .store(rate.clamp(1.0, 60.0).to_bits(), Ordering::Relaxed);
    }

    fn peak_decay_db_per_sec(&self) -> f32 {
        f32::from_bits(self.peak_decay_db_per_sec_bits.load(Ordering::Relaxed))
    }

    fn install_new_track(&self, track: Arc<DecodedTrack>) {
        if let Ok(mut guard) = self.loaded_track.lock() {
            *guard = Some(track.clone());
        }
        self.file_finished_no_loop.store(false, Ordering::Relaxed);
        if let Ok(mut tx_guard) = self.track_tx.lock() {
            if let Some(ref mut prod) = *tx_guard {
                let _ = prod.push(track);
            }
        }
    }

    fn set_track_tx(&self, prod: Producer<Arc<DecodedTrack>>) {
        if let Ok(mut g) = self.track_tx.lock() {
            *g = Some(prod);
        }
    }

    fn request_seek_norm(&self, norm: f32) {
        self.seek_norm_bits
            .store(norm.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        self.file_finished_no_loop.store(false, Ordering::Relaxed);
        self.seek_request_flag.store(true, Ordering::Release);
    }

    fn take_seek_request(&self) -> Option<f32> {
        if self.seek_request_flag.swap(false, Ordering::AcqRel) {
            Some(f32::from_bits(self.seek_norm_bits.load(Ordering::Relaxed)))
        } else {
            None
        }
    }

    fn set_playback_time(&self, pos_sec: f32, dur_sec: f32) {
        self.playback_pos_sec_bits
            .store(pos_sec.max(0.0).to_bits(), Ordering::Relaxed);
        self.track_duration_sec_bits
            .store(dur_sec.max(0.0).to_bits(), Ordering::Relaxed);
    }

    fn playback_time(&self) -> (f32, f32) {
        let pos = f32::from_bits(self.playback_pos_sec_bits.load(Ordering::Relaxed));
        let dur = f32::from_bits(self.track_duration_sec_bits.load(Ordering::Relaxed));
        (pos, dur)
    }

    fn set_status(&self, msg: impl Into<String>) {
        if let Ok(mut guard) = self.input_status.lock() {
            *guard = msg.into();
        }
    }

    fn status(&self) -> String {
        self.input_status
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn set_file_path(&self, path: String) {
        if let Ok(mut guard) = self.file_path.lock() {
            *guard = path;
        }
    }

    fn file_path(&self) -> String {
        self.file_path
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn set_file_status(&self, msg: impl Into<String>) {
        if let Ok(mut guard) = self.file_status.lock() {
            *guard = msg.into();
        }
    }

    fn file_status(&self) -> String {
        self.file_status
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn reset_held_peaks(&self) {
        for i in 0..MAX_BANDS {
            self.held_peaks[i].store(0.0_f32.to_bits(), Ordering::Relaxed);
            self.clip_latched[i].store(false, Ordering::Relaxed);
        }
        self.reset_peaks_flag.store(true, Ordering::Release);
    }

    fn reset_single_band(&self, idx: usize) {
        if idx < MAX_BANDS {
            self.held_peaks[idx].store(0.0_f32.to_bits(), Ordering::Relaxed);
            self.clip_latched[idx].store(false, Ordering::Relaxed);
            self.clear_band_idx.store(idx, Ordering::Release);
        }
    }

    fn capture_reference(&self, count: usize) {
        let n = count.min(MAX_BANDS);
        for i in 0..MAX_BANDS {
            let val = if i < n {
                f32::from_bits(self.levels[i].load(Ordering::Relaxed))
            } else {
                0.0
            };
            self.ref_levels[i].store(val.to_bits(), Ordering::Relaxed);
        }
        self.has_ref.store(true, Ordering::Release);
        self.show_ref.store(true, Ordering::Relaxed);
    }

    fn load_ref_levels_into(&self, count: usize, out: &mut [f32; MAX_BANDS]) -> bool {
        if !self.has_ref.load(Ordering::Acquire) || !self.show_ref.load(Ordering::Relaxed) {
            return false;
        }
        let n = count.min(MAX_BANDS);
        for i in 0..n {
            out[i] = f32::from_bits(self.ref_levels[i].load(Ordering::Relaxed));
        }
        true
    }

    fn store_meters(&self, levels: &[f32], peaks: &[f32], dt_sec: f32) {
        let count = levels.len().min(peaks.len()).min(MAX_BANDS);
        let hold_enabled = self.hold_peaks.load(Ordering::Relaxed);
        let reset_requested = self.reset_peaks_flag.swap(false, Ordering::AcqRel);
        let single_clear = self.clear_band_idx.swap(usize::MAX, Ordering::AcqRel);
        let decay_lin = 10.0_f32.powf(-(self.peak_decay_db_per_sec() * dt_sec.max(0.0)) / 20.0);

        for i in 0..MAX_BANDS {
            if i < count {
                let clear_this = reset_requested || single_clear == i;
                let lvl = levels[i].max(0.0);
                let pk = if clear_this { 0.0 } else { peaks[i].max(0.0) };
                self.levels[i].store(lvl.to_bits(), Ordering::Relaxed);
                self.peaks[i].store(pk.to_bits(), Ordering::Relaxed);

                if clear_this {
                    self.held_peaks[i].store(pk.to_bits(), Ordering::Relaxed);
                    self.clip_latched[i].store(false, Ordering::Relaxed);
                } else {
                    let lvl_db = level_to_db_value(lvl, -60.0);
                    let pk_db = level_to_db_value(pk, -60.0);
                    if lvl_db >= CLIP_LATCH_DB || pk_db >= CLIP_LATCH_DB {
                        self.clip_latched[i].store(true, Ordering::Relaxed);
                    }

                    if hold_enabled {
                        let prev_held = f32::from_bits(self.held_peaks[i].load(Ordering::Relaxed));
                        let next_held = prev_held.max(pk).max(lvl);
                        self.held_peaks[i].store(next_held.to_bits(), Ordering::Relaxed);
                    } else {
                        let prev_held = f32::from_bits(self.held_peaks[i].load(Ordering::Relaxed));
                        let decayed = prev_held * decay_lin;
                        let next_held = decayed.max(pk).max(lvl);
                        self.held_peaks[i].store(next_held.to_bits(), Ordering::Relaxed);
                    }
                }
            } else {
                self.levels[i].store(0.0_f32.to_bits(), Ordering::Relaxed);
                self.peaks[i].store(0.0_f32.to_bits(), Ordering::Relaxed);
                self.held_peaks[i].store(0.0_f32.to_bits(), Ordering::Relaxed);
                self.clip_latched[i].store(false, Ordering::Relaxed);
            }
        }
    }

    fn load_meters_into(
        &self,
        count: usize,
        levels: &mut [f32; MAX_BANDS],
        peaks: &mut [f32; MAX_BANDS],
        clipped: &mut [bool; MAX_BANDS],
    ) -> usize {
        let n = count.min(MAX_BANDS);
        for i in 0..n {
            levels[i] = f32::from_bits(self.levels[i].load(Ordering::Relaxed));
            peaks[i] = f32::from_bits(self.held_peaks[i].load(Ordering::Relaxed));
            clipped[i] = self.clip_latched[i].load(Ordering::Relaxed);
        }
        n
    }
}

fn push_live_samples_lockfree(prod: &mut Producer<f32>, interleaved: &[f32], channels: usize) {
    let ch = channels.max(1);
    for frame in interleaved.chunks(ch) {
        let mut sum = 0.0_f32;
        let mut count = 0_usize;
        for &s in frame {
            if s.is_finite() {
                sum += s;
                count += 1;
            }
        }
        let mono = if count > 0 { sum / count as f32 } else { 0.0 };
        if prod.slots() > 0 {
            let _ = prod.push(mono);
        }
    }
}

fn pop_live_block_lockfree(cons: &mut Consumer<f32>, out: &mut [f32]) -> usize {
    let mut n = 0;
    while n < out.len() {
        if let Ok(s) = cons.pop() {
            out[n] = s;
            n += 1;
        } else {
            break;
        }
    }
    n
}

struct LiveInputStream {
    _stream: cpal::Stream,
    sample_rate: f32,
}

fn try_start_live_input(
    state: Arc<SharedState>,
    producer_slot: &mut Option<Producer<f32>>,
) -> Option<LiveInputStream> {
    let mut producer = producer_slot.take()?;
    let host = cpal::default_host();
    let desired_name = state.selected_input_device();

    let device = if let Some(ref target) = desired_name {
        host.input_devices()
            .ok()
            .and_then(|mut devs| devs.find(|d| d.name().ok().as_deref() == Some(target.as_str())))
            .or_else(|| host.default_input_device())
    } else {
        host.default_input_device()
    };

    let Some(device) = device else {
        state.set_status("No input device found");
        *producer_slot = Some(producer);
        return None;
    };

    let device_name = device
        .name()
        .unwrap_or_else(|_| String::from("Default Input"));

    let Ok(supported) = device.default_input_config() else {
        state.set_status(format!("Unsupported config on {device_name}"));
        *producer_slot = Some(producer);
        return None;
    };

    if supported.sample_format() != cpal::SampleFormat::F32 {
        state.set_status(format!(
            "Input format {:?} not F32 on {device_name}",
            supported.sample_format()
        ));
        *producer_slot = Some(producer);
        return None;
    }

    let config: cpal::StreamConfig = supported.into();
    let channels = config.channels.max(1) as usize;
    let sample_rate = config.sample_rate.0 as f32;
    let err_state = state.clone();

    let stream = match device.build_input_stream(
        &config,
        move |data: &[f32], _| {
            push_live_samples_lockfree(&mut producer, data, channels);
        },
        move |err| {
            err_state.set_status(format!("Input stream error: {err}"));
        },
        None,
    ) {
        Ok(s) => s,
        Err(err) => {
            state.set_status(format!("Failed to build input stream: {err}"));
            return None;
        }
    };

    if let Err(err) = stream.play() {
        state.set_status(format!("Failed to start input stream: {err}"));
        return None;
    }

    state.set_status(format!("Live: {device_name} ({} Hz)", config.sample_rate.0));
    Some(LiveInputStream {
        _stream: stream,
        sample_rate,
    })
}

struct FilePlaybackRunner {
    _stream: cpal::Stream,
    sample_rate: f32,
}

fn try_start_file_playback_stream(
    state: Arc<SharedState>,
    initial_track: Arc<DecodedTrack>,
    mut track_rx: Consumer<Arc<DecodedTrack>>,
    mut file_producer: Producer<f32>,
) -> Option<FilePlaybackRunner> {
    let host = cpal::default_host();
    let Some(device) = host.default_output_device() else {
        state.set_file_status("No audio output device available (analyzing offline)");
        return None;
    };

    let device_name = device
        .name()
        .unwrap_or_else(|_| String::from("Default Output"));

    let Ok(supported) = device.default_output_config() else {
        state.set_file_status(format!("Unsupported output config on {device_name}"));
        return None;
    };

    if supported.sample_format() != cpal::SampleFormat::F32 {
        state.set_file_status(format!(
            "Output format {:?} not F32 on {device_name}",
            supported.sample_format()
        ));
        return None;
    }

    let config: cpal::StreamConfig = supported.into();
    let channels = config.channels.max(1) as usize;
    let out_sr = config.sample_rate.0 as f32;

    let stream_state = state.clone();
    let cb_state = stream_state.clone();
    let mut current_track: Arc<DecodedTrack> = initial_track;
    let mut pos: f64 = 0.0;
    let mut finished_reported = false;

    let stream = match device.build_output_stream(
        &config,
        move |data: &mut [f32], _| {
            while let Ok(next_track) = track_rx.pop() {
                current_track = next_track;
                pos = 0.0;
                finished_reported = false;
            }

            let track = &current_track;
            let len = track.samples.len();
            let dur_sec = if track.sample_rate > 1.0 {
                len as f32 / track.sample_rate
            } else {
                0.0
            };

            if cb_state.reload_file_flag.swap(false, Ordering::AcqRel) {
                pos = 0.0;
                finished_reported = false;
                cb_state.file_finished_no_loop.store(false, Ordering::Relaxed);
            }
            if let Some(seek_norm) = cb_state.take_seek_request() {
                pos = (seek_norm as f64) * (len.saturating_sub(1) as f64);
                finished_reported = false;
            }

            let paused = cb_state.file_paused.load(Ordering::Relaxed);
            let should_loop = cb_state.file_loop.load(Ordering::Relaxed);
            if should_loop {
                finished_reported = false;
                cb_state.file_finished_no_loop.store(false, Ordering::Relaxed);
            }
            let base_gain = cb_state.gain();
            let auto_trim = if cb_state.auto_gain.load(Ordering::Relaxed) {
                cb_state.auto_gain_trim()
            } else {
                1.0_f32
            };
            let gain = base_gain * auto_trim;
            let step = if out_sr > 1.0 {
                (track.sample_rate / out_sr) as f64
            } else {
                1.0_f64
            };

            if paused || track.samples.is_empty() {
                let pos_sec = if track.sample_rate > 1.0 {
                    (pos as f32) / track.sample_rate
                } else {
                    0.0
                };
                cb_state.set_playback_time(pos_sec, dur_sec);
                data.fill(0.0);
                return;
            }

            for frame in data.chunks_mut(channels) {
                let idx = pos as usize;
                let sample = if idx < len {
                    let frac = (pos - idx as f64) as f32;
                    let s0 = track.samples[idx];
                    let s1 = track.samples[(idx + 1).min(len - 1)];
                    (s0 + (s1 - s0) * frac) * gain
                } else if should_loop {
                    pos = 0.0;
                    track.samples[0] * gain
                } else {
                    if !finished_reported {
                        finished_reported = true;
                        cb_state.file_finished_no_loop.store(true, Ordering::Release);
                    }
                    0.0
                };

                for ch_sample in frame.iter_mut() {
                    *ch_sample = sample;
                }

                if file_producer.slots() > 0 {
                    let _ = file_producer.push(sample);
                }

                pos += step;
                if pos >= len as f64 {
                    if should_loop {
                        pos %= len as f64;
                    } else {
                        pos = len as f64;
                        if !finished_reported {
                            finished_reported = true;
                            cb_state.file_finished_no_loop.store(true, Ordering::Release);
                        }
                    }
                }
            }

            let pos_sec = if track.sample_rate > 1.0 {
                (pos as f32) / track.sample_rate
            } else {
                0.0
            };
            cb_state.set_playback_time(pos_sec, dur_sec);
        },
        move |err| {
            state.set_file_status(format!("Playback stream error: {err}"));
        },
        None,
    ) {
        Ok(s) => s,
        Err(err) => {
            stream_state.set_file_status(format!("Failed to start output stream: {err}"));
            return None;
        }
    };

    if let Err(err) = stream.play() {
        stream_state.set_file_status(format!("Failed to play output stream: {err}"));
        return None;
    }

    stream_state.set_file_status(format!(
        "Playing via {device_name} ({} Hz)",
        config.sample_rate.0
    ));

    Some(FilePlaybackRunner {
        _stream: stream,
        sample_rate: out_sr,
    })
}

struct StandaloneApp {
    state: Arc<SharedState>,
    scrub_drag_norm: Option<f32>,
    input_devices: Vec<String>,
    show_ballistics_panel: bool,
    applied_compact_style: Option<bool>,
}

impl StandaloneApp {
    fn refresh_input_devices(&mut self) {
        self.input_devices = list_input_devices();
    }

    fn load_path_and_play(&self, raw_path: &str) {
        let trimmed = raw_path.trim().trim_matches('\'').trim_matches('"').to_string();
        if trimmed.is_empty() {
            self.state
                .set_file_status("Invalid path: enter a file path, click Browse, or drop a .wav/.mp3");
            return;
        }
        self.state.set_file_path(trimmed.clone());
        let path = PathBuf::from(&trimmed);
        match load_audio_file_mono(&path) {
            Ok(decoded) => {
                let secs = decoded.samples.len() as f32 / decoded.sample_rate.max(1.0);
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("track")
                    .to_string();
                let sr = decoded.sample_rate as u32;
                self.state.set_playback_time(0.0, secs);
                self.state.install_new_track(Arc::new(decoded));
                self.state.reload_file_flag.store(true, Ordering::Release);
                self.state.file_paused.store(false, Ordering::Relaxed);
                self.state.set_file_status(format!("Loaded {name} ({sr} Hz)"));
                self.state.set_mode(SignalMode::AudioFile);
            }
            Err(err) => {
                self.state.set_file_status(err);
            }
        }
    }

    fn trigger_load_file(&self) {
        let raw_path = self.state.file_path();
        self.load_path_and_play(&raw_path);
    }

    fn handle_dropped_files(&self, ctx: &egui::Context) {
        let dropped_paths: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });

        if let Some(first_path) = dropped_paths.into_iter().next() {
            let path_str = first_path.to_string_lossy().to_string();
            self.load_path_and_play(&path_str);
        }
    }

    fn handle_shortcuts(&self, ctx: &egui::Context, current_mode: SignalMode) {
        let text_focused = ctx.memory(|m| m.focused().is_some());
        if text_focused {
            return;
        }
        ctx.input(|i| {
            if current_mode == SignalMode::AudioFile && i.key_pressed(egui::Key::Space) {
                let paused = self.state.file_paused.load(Ordering::Relaxed);
                self.state.file_paused.store(!paused, Ordering::Relaxed);
            }
            if i.key_pressed(egui::Key::R) {
                self.state.reset_held_peaks();
            }
        });
    }

    fn draw_db_label_with_shadow(
        painter: &egui::Painter,
        pos: egui::Pos2,
        text: &str,
        font_size: f32,
        color: egui::Color32,
    ) {
        painter.text(
            egui::pos2(pos.x + 1.0, pos.y + 1.0),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::monospace(font_size),
            egui::Color32::from_rgba_unmultiplied(0, 0, 0, 220),
        );
        painter.text(
            pos,
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::monospace(font_size),
            color,
        );
    }

    fn db_ticks_for_floor(min_db: f32) -> ([f32; 6], usize) {
        if min_db <= -55.0 {
            ([0.0, -12.0, -24.0, -36.0, -48.0, -60.0], 6)
        } else {
            ([0.0, -12.0, -24.0, -36.0, -48.0, -60.0], 5)
        }
    }

    fn draw_vertical_bars(
        &self,
        ui: &mut egui::Ui,
        labels: &[&str],
        levels: &[f32],
        peaks: &[f32],
        clipped: &[bool],
        ref_levels: Option<&[f32]>,
        avail: egui::Vec2,
        min_db: f32,
        compact: bool,
    ) {
        let n = levels.len().max(1);
        let span_db = (MAX_DB_CEILING - min_db).max(1.0);
        let scale_axis_width = 48.0_f32;
        let gap = if compact { 6.0_f32 } else { 9.0_f32 };
        let top_margin = if compact { 12.0_f32 } else { 16.0_f32 };
        let bottom_margin = 6.0_f32;
        let label_row_height = if compact { 22.0_f32 } else { 26.0_f32 };
        let grid_area_width = (avail.x - scale_axis_width - 12.0).max(60.0);
        let total_gaps = gap * (n.saturating_sub(1)) as f32;
        let min_col_w = if n == 8 { 28.0_f32 } else { 18.0_f32 };
        let col_width = ((grid_area_width - total_gaps) / n as f32).max(min_col_w);
        let meter_height = (avail.y - top_margin - bottom_margin - label_row_height).max(64.0);

        let (all_ticks, tick_len) = Self::db_ticks_for_floor(min_db);
        let db_ticks = &all_ticks[..tick_len];
        let seg_count = if compact { 20_usize } else { 26_usize };
        let seg_gap = 2.2_f32;

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;

            let (scale_rect, _) = ui.allocate_exact_size(
                egui::vec2(
                    scale_axis_width,
                    top_margin + meter_height + label_row_height + bottom_margin,
                ),
                egui::Sense::hover(),
            );
            let scale_painter = ui.painter();
            let meter_top_y = scale_rect.min.y + top_margin;
            let meter_bottom_y = meter_top_y + meter_height;

            for &db in db_ticks {
                let norm = ((db - min_db) / span_db).clamp(0.0, 1.0);
                let raw_y = meter_bottom_y - meter_height * norm;
                let clamped_y = raw_y.clamp(meter_top_y + 6.0, meter_bottom_y - 6.0);
                scale_painter.text(
                    egui::pos2(scale_rect.right() - 6.0, clamped_y),
                    egui::Align2::RIGHT_CENTER,
                    format!("{db:.0}"),
                    egui::FontId::monospace(10.0),
                    if db >= -1.0 {
                        egui::Color32::from_rgb(235, 110, 95)
                    } else {
                        egui::Color32::from_rgb(162, 168, 180)
                    },
                );
            }

            let columns_origin_x = scale_rect.right() + 4.0;
            let hold_active = self.state.hold_peaks.load(Ordering::Relaxed);

            for (i, &level) in levels.iter().enumerate() {
                let x0 = columns_origin_x + i as f32 * (col_width + gap);
                let rect = egui::Rect::from_min_size(
                    egui::pos2(x0, meter_top_y),
                    egui::vec2(col_width, meter_height),
                );

                if ui
                    .interact(rect, ui.id().with(("vbar", i)), egui::Sense::click())
                    .clicked()
                {
                    self.state.reset_single_band(i);
                }

                let painter = ui.painter();
                painter.rect_filled(rect, 4.0, egui::Color32::from_rgb(12, 14, 18));

                let norm_level =
                    SpectrumAnalyzer::level_to_norm_db(level, min_db, MAX_DB_CEILING).clamp(0.0, 1.0);
                let norm_peak =
                    SpectrumAnalyzer::level_to_norm_db(peaks[i], min_db, MAX_DB_CEILING)
                        .clamp(0.0, 1.0);
                let db_val = level_to_db_value(level, min_db);
                let peak_db_val = level_to_db_value(peaks[i], min_db);
                let is_latched_clip = clipped.get(i).copied().unwrap_or(false);
                let is_clip = is_latched_clip || db_val >= -2.0 || peak_db_val >= -1.0;

                let total_seg_gaps = seg_gap * (seg_count.saturating_sub(1)) as f32;
                let seg_h = ((meter_height - 4.0 - total_seg_gaps) / seg_count as f32).max(2.0);
                let active_segs = ((norm_level * seg_count as f32).ceil() as usize).min(seg_count);

                for s in 0..seg_count {
                    let seg_bottom = rect.max.y - 2.0 - s as f32 * (seg_h + seg_gap);
                    let seg_top = (seg_bottom - seg_h).max(rect.min.y + 2.0);
                    if seg_bottom <= rect.min.y + 2.0 {
                        break;
                    }
                    let seg_rect = egui::Rect::from_min_max(
                        egui::pos2(rect.min.x + 2.0, seg_top),
                        egui::pos2(rect.max.x - 2.0, seg_bottom),
                    );

                    if norm_level > 0.0 && s < active_segs {
                        let frac = (s as f32 + 0.5) / seg_count as f32;
                        painter.rect_filled(seg_rect, 1.5, segment_color(frac, is_clip));
                    } else {
                        painter.rect_filled(
                            seg_rect,
                            1.5,
                            egui::Color32::from_rgb(28, 22, 26),
                        );
                    }
                }

                if let Some(refs) = ref_levels {
                    if let Some(&r_lvl) = refs.get(i) {
                        let norm_ref =
                            SpectrumAnalyzer::level_to_norm_db(r_lvl, min_db, MAX_DB_CEILING)
                                .clamp(0.0, 1.0);
                        if norm_ref > 0.004 {
                            let ry = rect.max.y - 2.0 - norm_ref * (meter_height - 4.0);
                            let ref_rect = egui::Rect::from_min_max(
                                egui::pos2(rect.min.x + 1.0, (ry - 2.0).max(rect.min.y + 1.0)),
                                egui::pos2(rect.max.x - 1.0, (ry + 2.0).min(rect.max.y - 1.0)),
                            );
                            painter.rect_filled(
                                ref_rect,
                                1.0,
                                egui::Color32::from_rgba_unmultiplied(110, 205, 255, 135),
                            );
                            painter.rect_stroke(
                                ref_rect,
                                1.0,
                                egui::Stroke::new(
                                    1.0_f32,
                                    egui::Color32::from_rgba_unmultiplied(185, 238, 255, 220),
                                ),
                            );
                        }
                    }
                }

                let peak_y = if norm_peak > 0.005 {
                    let py = rect.max.y - 2.0 - norm_peak * (meter_height - 4.0);
                    let peak_top = (py - 3.5).max(rect.min.y + 1.0);
                    let peak_rect = egui::Rect::from_min_max(
                        egui::pos2(rect.min.x + 1.5, peak_top),
                        egui::pos2(rect.max.x - 1.5, py.max(peak_top + 2.0)),
                    );
                    let peak_color = if peak_db_val >= -2.0 || is_latched_clip {
                        egui::Color32::from_rgb(255, 96, 68)
                    } else if hold_active {
                        egui::Color32::from_rgb(95, 220, 255)
                    } else {
                        egui::Color32::from_rgb(255, 224, 72)
                    };
                    painter.rect_filled(peak_rect, 1.0, peak_color);
                    Some(peak_top)
                } else {
                    None
                };

                for &db in db_ticks {
                    let norm = ((db - min_db) / span_db).clamp(0.0, 1.0);
                    let y = rect.max.y - 2.0 - norm * (meter_height - 4.0);
                    let line_color = if db >= -2.0 {
                        egui::Color32::from_rgba_unmultiplied(255, 85, 65, 115)
                    } else {
                        egui::Color32::from_rgba_unmultiplied(220, 226, 238, 38)
                    };
                    painter.line_segment(
                        [egui::pos2(rect.min.x + 1.0, y), egui::pos2(rect.max.x - 1.0, y)],
                        egui::Stroke::new(1.0_f32, line_color),
                    );
                }

                let border_color = if is_latched_clip {
                    egui::Color32::from_rgb(255, 70, 54)
                } else if is_clip {
                    egui::Color32::from_rgb(255, 95, 70)
                } else {
                    egui::Color32::from_rgb(66, 72, 84)
                };
                painter.rect_stroke(
                    rect,
                    4.0,
                    egui::Stroke::new(
                        if is_latched_clip { 1.6_f32 } else { 1.0_f32 },
                        border_color,
                    ),
                );

                if is_latched_clip {
                    let badge_rect = egui::Rect::from_min_max(
                        egui::pos2(rect.min.x + 2.0, rect.min.y + 2.0),
                        egui::pos2(rect.max.x - 2.0, (rect.min.y + 15.0).min(rect.max.y - 2.0)),
                    );
                    painter.rect_filled(badge_rect, 2.0, egui::Color32::from_rgb(218, 36, 32));
                    painter.text(
                        badge_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "CLIP",
                        egui::FontId::monospace(8.5),
                        egui::Color32::WHITE,
                    );
                }

                let shown_val = if hold_active { peaks[i] } else { level };
                let db_text = level_to_db_string(shown_val, min_db);
                let font_size = if col_width >= 76.0 {
                    11.5
                } else if col_width >= 48.0 {
                    10.0
                } else {
                    8.5
                };
                let min_label_y = if is_latched_clip {
                    rect.min.y + 22.0
                } else {
                    rect.min.y + 11.0
                };
                let bottom_pinned_y = rect.max.y - 12.0;
                let active_top_y = rect.max.y
                    - 2.0
                    - norm_level.max(norm_peak) * (meter_height - 4.0)
                    - 10.0;
                let mut target_y = if norm_level <= 0.08 && norm_peak <= 0.08 {
                    bottom_pinned_y
                } else {
                    active_top_y.min(bottom_pinned_y)
                };
                if let Some(ptop) = peak_y {
                    let above_peak_y = ptop - font_size * 0.75 - 2.0;
                    if above_peak_y >= min_label_y {
                        target_y = target_y.min(above_peak_y);
                    }
                }
                let clamped_y = target_y.clamp(min_label_y, bottom_pinned_y.max(min_label_y));
                let text_color = if is_clip {
                    egui::Color32::from_rgb(255, 236, 138)
                } else if hold_active {
                    egui::Color32::from_rgb(165, 236, 255)
                } else {
                    egui::Color32::from_rgb(245, 247, 250)
                };
                Self::draw_db_label_with_shadow(
                    painter,
                    egui::pos2(rect.center().x, clamped_y),
                    &db_text,
                    font_size,
                    text_color,
                );

                let lbl = labels[i];
                let lbl_font_size = if lbl.len() > 7 { 10.0 } else { 11.5 };
                painter.text(
                    egui::pos2(rect.center().x, rect.max.y + label_row_height * 0.5),
                    egui::Align2::CENTER_CENTER,
                    lbl,
                    egui::FontId::proportional(lbl_font_size),
                    egui::Color32::from_rgb(212, 216, 224),
                );
            }
        });
    }

    fn draw_horizontal_bars(
        &self,
        ui: &mut egui::Ui,
        labels: &[&str],
        levels: &[f32],
        peaks: &[f32],
        clipped: &[bool],
        ref_levels: Option<&[f32]>,
        avail: egui::Vec2,
        min_db: f32,
        compact: bool,
    ) {
        let n = levels.len().max(1);
        let span_db = (MAX_DB_CEILING - min_db).max(1.0);
        let band_label_width = 76.0_f32;
        let db_readout_width = 86.0_f32;
        let right_pad = 18.0_f32;
        let row_gap = if compact { 4.5_f32 } else { 8.0_f32 };
        let scale_header_height = if compact { 20.0_f32 } else { 24.0_f32 };
        let bottom_pad = 6.0_f32;

        let total_gaps = row_gap * (n.saturating_sub(1)) as f32;
        let min_row_h = if compact { 15.0_f32 } else { 20.0_f32 };
        let row_height =
            ((avail.y - scale_header_height - bottom_pad - total_gaps) / n as f32).max(min_row_h);
        let bar_area_width =
            (avail.x - band_label_width - db_readout_width - right_pad - 12.0).max(80.0);

        let (mut all_ticks, tick_len) = Self::db_ticks_for_floor(min_db);
        all_ticks[..tick_len].reverse();
        let db_ticks = &all_ticks[..tick_len];
        let seg_count = if compact { 26_usize } else { 34_usize };
        let seg_gap = 2.2_f32;

        let origin = ui.cursor().min;
        let hold_active = self.state.hold_peaks.load(Ordering::Relaxed);

        let bars_x0 = origin.x + band_label_width + 6.0;
        let bars_x1 = bars_x0 + bar_area_width;
        let readout_center_x = bars_x1 + 6.0 + db_readout_width * 0.5;

        {
            let painter = ui.painter();
            for &db in db_ticks {
                let norm = ((db - min_db) / span_db).clamp(0.0, 1.0);
                let raw_x = bars_x0 + 2.0 + norm * (bar_area_width - 4.0);
                let clamped_x = raw_x.clamp(bars_x0 + 18.0, bars_x1 - 14.0);
                painter.text(
                    egui::pos2(clamped_x, origin.y + scale_header_height * 0.5),
                    egui::Align2::CENTER_CENTER,
                    format!("{db:.0}"),
                    egui::FontId::monospace(10.0),
                    egui::Color32::from_rgb(162, 168, 180),
                );
            }
        }

        let rows_y0 = origin.y + scale_header_height + 2.0;

        for (i, &level) in levels.iter().enumerate() {
            let y0 = rows_y0 + i as f32 * (row_height + row_gap);
            let rect = egui::Rect::from_min_size(
                egui::pos2(bars_x0, y0),
                egui::vec2(bar_area_width, row_height),
            );

            if ui
                .interact(rect, ui.id().with(("hbar", i)), egui::Sense::click())
                .clicked()
            {
                self.state.reset_single_band(i);
            }

            let painter = ui.painter();
            painter.text(
                egui::pos2(origin.x + band_label_width - 5.0, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                labels[i],
                egui::FontId::proportional(11.5),
                egui::Color32::from_rgb(212, 216, 224),
            );

            painter.rect_filled(rect, 4.0, egui::Color32::from_rgb(12, 14, 18));

            let norm_level =
                SpectrumAnalyzer::level_to_norm_db(level, min_db, MAX_DB_CEILING).clamp(0.0, 1.0);
            let norm_peak =
                SpectrumAnalyzer::level_to_norm_db(peaks[i], min_db, MAX_DB_CEILING)
                    .clamp(0.0, 1.0);
            let db_val = level_to_db_value(level, min_db);
            let peak_db_val = level_to_db_value(peaks[i], min_db);
            let is_latched_clip = clipped.get(i).copied().unwrap_or(false);
            let is_clip = is_latched_clip || db_val >= -2.0 || peak_db_val >= -1.0;

            let total_seg_gaps = seg_gap * (seg_count.saturating_sub(1)) as f32;
            let seg_w = ((bar_area_width - 4.0 - total_seg_gaps) / seg_count as f32).max(2.0);
            let active_segs = ((norm_level * seg_count as f32).ceil() as usize).min(seg_count);

            for s in 0..seg_count {
                let seg_left = rect.min.x + 2.0 + s as f32 * (seg_w + seg_gap);
                let seg_right = (seg_left + seg_w).min(rect.max.x - 2.0);
                if seg_left >= rect.max.x - 2.0 {
                    break;
                }
                let seg_rect = egui::Rect::from_min_max(
                    egui::pos2(seg_left, rect.min.y + 2.0),
                    egui::pos2(seg_right, rect.max.y - 2.0),
                );
                if norm_level > 0.0 && s < active_segs {
                    let frac = (s as f32 + 0.5) / seg_count as f32;
                    painter.rect_filled(seg_rect, 1.5, segment_color(frac, is_clip));
                } else {
                    painter.rect_filled(
                        seg_rect,
                        1.5,
                        egui::Color32::from_rgb(28, 22, 26),
                    );
                }
            }

            if let Some(refs) = ref_levels {
                if let Some(&r_lvl) = refs.get(i) {
                    let norm_ref =
                        SpectrumAnalyzer::level_to_norm_db(r_lvl, min_db, MAX_DB_CEILING)
                            .clamp(0.0, 1.0);
                    if norm_ref > 0.004 {
                        let rx = rect.min.x + 2.0 + norm_ref * (bar_area_width - 4.0);
                        let ref_rect = egui::Rect::from_min_max(
                            egui::pos2((rx - 2.0).max(rect.min.x + 1.0), rect.min.y + 1.0),
                            egui::pos2((rx + 2.0).min(rect.max.x - 1.0), rect.max.y - 1.0),
                        );
                        painter.rect_filled(
                            ref_rect,
                            1.0,
                            egui::Color32::from_rgba_unmultiplied(110, 205, 255, 135),
                        );
                        painter.rect_stroke(
                            ref_rect,
                            1.0,
                            egui::Stroke::new(
                                1.0_f32,
                                egui::Color32::from_rgba_unmultiplied(185, 238, 255, 220),
                            ),
                        );
                    }
                }
            }

            if norm_peak > 0.005 {
                let peak_x = rect.min.x + 2.0 + norm_peak * (bar_area_width - 4.0);
                let peak_left = (peak_x - 3.5).max(rect.min.x + 1.0);
                let peak_rect = egui::Rect::from_min_max(
                    egui::pos2(peak_left, rect.min.y + 1.5),
                    egui::pos2(peak_x.max(peak_left + 2.0), rect.max.y - 1.5),
                );
                let peak_color = if peak_db_val >= -2.0 || is_latched_clip {
                    egui::Color32::from_rgb(255, 96, 68)
                } else if hold_active {
                    egui::Color32::from_rgb(95, 220, 255)
                } else {
                    egui::Color32::from_rgb(255, 224, 72)
                };
                painter.rect_filled(peak_rect, 1.0, peak_color);
            }

            for &db in db_ticks {
                let norm = ((db - min_db) / span_db).clamp(0.0, 1.0);
                let x = rect.min.x + 2.0 + norm * (bar_area_width - 4.0);
                let line_color = if db >= -2.0 {
                    egui::Color32::from_rgba_unmultiplied(255, 85, 65, 115)
                } else {
                    egui::Color32::from_rgba_unmultiplied(220, 226, 238, 38)
                };
                painter.line_segment(
                    [egui::pos2(x, rect.min.y + 1.0), egui::pos2(x, rect.max.y - 1.0)],
                    egui::Stroke::new(1.0_f32, line_color),
                );
            }

            let border_color = if is_latched_clip {
                egui::Color32::from_rgb(255, 70, 54)
            } else if is_clip {
                egui::Color32::from_rgb(255, 95, 70)
            } else {
                egui::Color32::from_rgb(66, 72, 84)
            };
            painter.rect_stroke(
                rect,
                4.0,
                egui::Stroke::new(
                    if is_latched_clip { 1.6_f32 } else { 1.0_f32 },
                    border_color,
                ),
            );

            let shown_val = if hold_active { peaks[i] } else { level };
            let db_text = level_to_db_string(shown_val, min_db);
            let left_pinned_x = rect.min.x + 28.0;
            let active_tip_x =
                rect.min.x + 2.0 + norm_level.max(norm_peak) * (bar_area_width - 4.0) - 26.0;
            let target_x = if norm_level <= 0.08 && norm_peak <= 0.08 {
                left_pinned_x
            } else {
                active_tip_x.max(left_pinned_x)
            };
            let clamped_x = target_x.clamp(left_pinned_x, (rect.max.x - 28.0).max(left_pinned_x));
            let text_color = if is_clip {
                egui::Color32::from_rgb(255, 236, 138)
            } else if hold_active {
                egui::Color32::from_rgb(165, 236, 255)
            } else {
                egui::Color32::from_rgb(245, 247, 250)
            };
            Self::draw_db_label_with_shadow(
                painter,
                egui::pos2(clamped_x, rect.center().y),
                &db_text,
                10.5,
                text_color,
            );

            let readout_text = if is_latched_clip {
                format!("{db_text} CLIP")
            } else {
                db_text
            };
            painter.text(
                egui::pos2(readout_center_x, rect.center().y),
                egui::Align2::CENTER_CENTER,
                &readout_text,
                egui::FontId::monospace(10.5),
                if is_latched_clip {
                    egui::Color32::from_rgb(255, 96, 72)
                } else {
                    text_color
                },
            );
        }

        let total_height = scale_header_height + 2.0 + n as f32 * row_height + total_gaps + bottom_pad;
        let _ = ui.allocate_exact_size(
            egui::vec2(avail.x, total_height.max(64.0)),
            egui::Sense::hover(),
        );
    }
}

impl eframe::App for StandaloneApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let compact = self.state.compact_ui.load(Ordering::Relaxed);
        if self.applied_compact_style != Some(compact) {
            apply_pro_style(ctx, compact);
            self.applied_compact_style = Some(compact);
        }

        self.handle_dropped_files(ctx);

        let is_hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let pointer_moving = ctx.input(|i| i.pointer.is_moving() || i.pointer.any_down());
        let min_db = self.state.db_floor().min_db();
        let band_count = self.state.band_count();
        let current_mode = self.state.mode();

        self.handle_shortcuts(ctx, current_mode);

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.spacing_mut().item_spacing = if compact {
                egui::vec2(6.0, 4.0)
            } else {
                egui::vec2(7.0, 6.0)
            };

            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("BANDSCOPE")
                        .text_style(egui::TextStyle::Heading)
                        .strong()
                        .color(egui::Color32::from_rgb(235, 240, 248)),
                );
                ui.label(
                    egui::RichText::new("SPECTRAL ANALYZER")
                        .monospace()
                        .small()
                        .color(egui::Color32::from_rgb(122, 132, 148)),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut is_compact = compact;
                    if ui.toggle_value(&mut is_compact, "Compact").changed() {
                        self.state.compact_ui.store(is_compact, Ordering::Relaxed);
                    }
                    if ui
                        .selectable_label(self.show_ballistics_panel, "Ballistics & Scale")
                        .clicked()
                    {
                        self.show_ballistics_panel = !self.show_ballistics_panel;
                    }
                });
            });

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    egui::RichText::new("Source:")
                        .strong()
                        .color(egui::Color32::from_rgb(175, 182, 196)),
                );
                for mode in [
                    SignalMode::Off,
                    SignalMode::Hz60,
                    SignalMode::Hz250,
                    SignalMode::Hz1000,
                    SignalMode::Hz4000,
                    SignalMode::Noise,
                    SignalMode::LiveInput,
                    SignalMode::AudioFile,
                ] {
                    if ui
                        .selectable_label(current_mode == mode, mode.label())
                        .clicked()
                    {
                        if mode == SignalMode::LiveInput {
                            self.refresh_input_devices();
                        }
                        self.state.set_mode(mode);
                    }
                }

                if current_mode == SignalMode::LiveInput {
                    ui.add_space(4.0);
                    let selected_label = self
                        .state
                        .selected_input_device()
                        .unwrap_or_else(|| String::from("System Default"));
                    egui::ComboBox::from_id_salt("live_input_device_combo")
                        .selected_text(&selected_label)
                        .width(200.0)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(
                                    self.state.selected_input_device().is_none(),
                                    "System Default",
                                )
                                .clicked()
                            {
                                self.state.set_selected_input_device(None);
                            }
                            for dev_name in &self.input_devices {
                                let is_sel = self.state.selected_input_device().as_deref()
                                    == Some(dev_name.as_str());
                                if ui.selectable_label(is_sel, dev_name).clicked() {
                                    self.state
                                        .set_selected_input_device(Some(dev_name.clone()));
                                }
                            }
                        });
                    if ui.small_button("Refresh").clicked() {
                        self.refresh_input_devices();
                    }
                }
            });

            if current_mode == SignalMode::AudioFile {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        egui::RichText::new("Audio Path:")
                            .color(egui::Color32::from_rgb(175, 182, 196)),
                    );
                    let mut path_buf = self.state.file_path();
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut path_buf)
                            .desired_width(245.0)
                            .hint_text("Drop .wav/.mp3, Browse, or enter path"),
                    );
                    if response.changed() {
                        self.state.set_file_path(path_buf);
                    }
                    if ui.button("Browse...").clicked() {
                        if let Some(picked) = pick_audio_file_native() {
                            let picked_str = picked.to_string_lossy().to_string();
                            self.load_path_and_play(&picked_str);
                        }
                    }
                    if ui.button("Load & Play").clicked()
                        || (response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        self.trigger_load_file();
                    }
                    let paused = self.state.file_paused.load(Ordering::Relaxed);
                    if ui.button(if paused { "Resume" } else { "Pause" }).clicked() {
                        self.state.file_paused.store(!paused, Ordering::Relaxed);
                    }
                    if ui.button("Restart").clicked() {
                        self.state.reload_file_flag.store(true, Ordering::Release);
                        self.state.file_paused.store(false, Ordering::Relaxed);
                        self.state
                            .file_finished_no_loop
                            .store(false, Ordering::Relaxed);
                    }
                    let mut looping = self.state.file_loop.load(Ordering::Relaxed);
                    if ui.checkbox(&mut looping, "Loop").changed() {
                        self.state.file_loop.store(looping, Ordering::Relaxed);
                    }
                });

                let (pos_sec, dur_sec) = self.state.playback_time();
                let live_norm = if dur_sec > 0.01 {
                    (pos_sec / dur_sec).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let mut scrub_norm = self.scrub_drag_norm.unwrap_or(live_norm);
                let display_pos_sec = if let Some(drag_n) = self.scrub_drag_norm {
                    drag_n * dur_sec
                } else {
                    pos_sec
                };

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.allocate_ui_with_layout(
                        egui::vec2(92.0, 18.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            let label_color = if self.scrub_drag_norm.is_some() {
                                egui::Color32::from_rgb(120, 215, 255)
                            } else {
                                egui::Color32::from_rgb(200, 206, 218)
                            };
                            ui.label(
                                egui::RichText::new(format!(
                                    "{} / {}",
                                    format_mm_ss(display_pos_sec),
                                    format_mm_ss(dur_sec)
                                ))
                                .monospace()
                                .small()
                                .color(label_color),
                            );
                        },
                    );
                    let slider = ui.add_enabled(
                        dur_sec > 0.01,
                        egui::Slider::new(&mut scrub_norm, 0.0..=1.0)
                            .show_value(false)
                            .clamping(egui::SliderClamping::Always)
                            .custom_formatter(|_, _| String::new()),
                    );
                    if slider.dragged() {
                        self.scrub_drag_norm = Some(scrub_norm);
                    } else if slider.drag_stopped() {
                        self.state.request_seek_norm(scrub_norm);
                        self.scrub_drag_norm = None;
                    } else if slider.changed() {
                        self.state.request_seek_norm(scrub_norm);
                        self.scrub_drag_norm = None;
                    }
                });
            }

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;

                ui.label(
                    egui::RichText::new("Bands:")
                        .strong()
                        .color(egui::Color32::from_rgb(175, 182, 196)),
                );
                let current_bands = self.state.band_count();
                for (count, label) in [
                    (BandCount::Five, "5"),
                    (BandCount::Eight, "8"),
                    (BandCount::Twelve, "12"),
                ] {
                    if ui.selectable_label(current_bands == count, label).clicked() {
                        self.state.set_band_count(count);
                    }
                }

                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);

                ui.label(
                    egui::RichText::new("View:")
                        .strong()
                        .color(egui::Color32::from_rgb(175, 182, 196)),
                );
                let current_orientation = self.state.orientation();
                for orient in [MeterOrientation::Vertical, MeterOrientation::Horizontal] {
                    if ui
                        .selectable_label(current_orientation == orient, orient.label())
                        .clicked()
                    {
                        self.state.set_orientation(orient);
                    }
                }

                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);

                let mut hold_peaks = self.state.hold_peaks.load(Ordering::Relaxed);
                if ui.checkbox(&mut hold_peaks, "Hold Peaks").changed() {
                    self.state.hold_peaks.store(hold_peaks, Ordering::Relaxed);
                }
                if ui.button("Reset Peaks").clicked() {
                    self.state.reset_held_peaks();
                }

                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);

                if ui.button("Capture Ref").clicked() {
                    self.state.capture_reference(band_count.len());
                }
                let has_ref = self.state.has_ref.load(Ordering::Acquire);
                let mut show_ref = self.state.show_ref.load(Ordering::Relaxed);
                if ui
                    .add_enabled(has_ref, egui::Checkbox::new(&mut show_ref, "Show Ref"))
                    .changed()
                {
                    self.state.show_ref.store(show_ref, Ordering::Relaxed);
                }

                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);

                let mut auto_gain = self.state.auto_gain.load(Ordering::Relaxed);
                let trim_val = self.state.auto_gain_trim();
                let auto_label = if auto_gain {
                    format!("Auto-Gain ({trim_val:.2}x)")
                } else {
                    String::from("Auto-Gain")
                };
                if ui.checkbox(&mut auto_gain, auto_label).changed() {
                    self.state.auto_gain.store(auto_gain, Ordering::Relaxed);
                }

                let mut gain = self.state.gain();
                let gain_label = if auto_gain { "Base Gain" } else { "Gain" };
                if ui
                    .add(
                        egui::Slider::new(&mut gain, 0.0..=2.0)
                            .text(gain_label)
                            .clamping(egui::SliderClamping::Always),
                    )
                    .changed()
                {
                    self.state.set_gain(gain);
                }
            });

            if self.show_ballistics_panel {
                ui.group(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;

                        ui.label(
                            egui::RichText::new("Range:")
                                .strong()
                                .color(egui::Color32::from_rgb(175, 182, 196)),
                        );
                        let current_floor = self.state.db_floor();
                        for floor in [DbFloor::Minus48, DbFloor::Minus60] {
                            if ui
                                .selectable_label(current_floor == floor, floor.label())
                                .clicked()
                            {
                                self.state.set_db_floor(floor);
                            }
                        }

                        ui.separator();

                        ui.label(
                            egui::RichText::new("Tilt:")
                                .strong()
                                .color(egui::Color32::from_rgb(175, 182, 196)),
                        );
                        let current_weight = self.state.weighting();
                        for w in [WeightingMode::Flat, WeightingMode::TiltPlus3Db] {
                            if ui
                                .selectable_label(current_weight == w, w.label())
                                .clicked()
                            {
                                self.state.set_weighting(w);
                            }
                        }

                        ui.separator();

                        let mut attack = self.state.attack_ms();
                        if ui
                            .add(
                                egui::Slider::new(&mut attack, 1.0..=200.0)
                                    .text("Attack ms")
                                    .clamping(egui::SliderClamping::Always),
                            )
                            .changed()
                        {
                            self.state.set_attack_ms(attack);
                        }

                        let mut release = self.state.release_ms();
                        if ui
                            .add(
                                egui::Slider::new(&mut release, 20.0..=1000.0)
                                    .text("Release ms")
                                    .clamping(egui::SliderClamping::Always),
                            )
                            .changed()
                        {
                            self.state.set_release_ms(release);
                        }

                        let mut decay = self.state.peak_decay_db_per_sec();
                        if ui
                            .add(
                                egui::Slider::new(&mut decay, 1.0..=60.0)
                                    .text("Peak Fall dB/s")
                                    .clamping(egui::SliderClamping::Always),
                            )
                            .changed()
                        {
                            self.state.set_peak_decay_db_per_sec(decay);
                        }
                    });
                });
            }

            let status_text = match current_mode {
                SignalMode::LiveInput => self.state.status(),
                SignalMode::AudioFile => {
                    if self.state.file_finished_no_loop.load(Ordering::Acquire) {
                        format!("{} — Finished (Loop off)", self.state.file_status())
                    } else {
                        self.state.file_status()
                    }
                }
                mode => format!(
                    "Mode: {} | Drop .wav/.mp3 to load • Click meter or press R to reset peaks/clip • Space toggles file pause",
                    mode.label()
                ),
            };
            ui.add_space(2.0);
            ui.add_sized(
                [ui.available_width(), if compact { 20.0 } else { 24.0 }],
                egui::Label::new(
                    egui::RichText::new(status_text)
                        .small()
                        .color(egui::Color32::from_rgb(154, 162, 178)),
                )
                .truncate(),
            );

            ui.separator();

            let labels: &[&str] = match band_count {
                BandCount::Five => &["Bass", "Low-Mid", "Mid", "High-Mid", "High"],
                BandCount::Eight => &[
                    "Sub", "Bass", "Low", "Low-Mid", "Mid", "High-Mid", "Presence", "Air",
                ],
                BandCount::Twelve => &[
                    "30", "60", "120", "250", "500", "1k", "2k", "4k", "6k", "8k", "12k", "16k",
                ],
            };
            let mut levels = [0.0_f32; MAX_BANDS];
            let mut peaks = [0.0_f32; MAX_BANDS];
            let mut clipped = [false; MAX_BANDS];
            let active_n = self.state.load_meters_into(
                band_count.len(),
                &mut levels,
                &mut peaks,
                &mut clipped,
            );
            let mut ref_buf = [0.0_f32; MAX_BANDS];
            let has_active_ref = self.state.load_ref_levels_into(active_n, &mut ref_buf);
            let ref_slice = if has_active_ref {
                Some(&ref_buf[..active_n])
            } else {
                None
            };
            let avail = ui.available_size();

            let mut any_non_zero = false;
            for i in 0..active_n {
                if levels[i] > 1e-6 || peaks[i] > 1e-6 {
                    any_non_zero = true;
                    break;
                }
            }

            match self.state.orientation() {
                MeterOrientation::Vertical => {
                    self.draw_vertical_bars(
                        ui,
                        labels,
                        &levels[..active_n],
                        &peaks[..active_n],
                        &clipped[..active_n],
                        ref_slice,
                        avail,
                        min_db,
                        compact,
                    );
                }
                MeterOrientation::Horizontal => {
                    self.draw_horizontal_bars(
                        ui,
                        labels,
                        &levels[..active_n],
                        &peaks[..active_n],
                        &clipped[..active_n],
                        ref_slice,
                        avail,
                        min_db,
                        compact,
                    );
                }
            }

            if is_hovering_files {
                let overlay_rect = ui.max_rect();
                let painter = ui.painter();
                painter.rect_filled(
                    overlay_rect,
                    4.0,
                    egui::Color32::from_rgba_unmultiplied(15, 22, 32, 195),
                );
                painter.rect_stroke(
                    overlay_rect.shrink(6.0),
                    4.0,
                    egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(90, 185, 255)),
                );
                painter.text(
                    overlay_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "Drop .wav or .mp3 file to load & play",
                    egui::FontId::proportional(18.0),
                    egui::Color32::WHITE,
                );
            }

            let repaint_delay =
                if current_mode == SignalMode::Off && !any_non_zero && !pointer_moving && !is_hovering_files {
                    Duration::from_millis(60)
                } else {
                    Duration::from_millis(16)
                };
            ctx.request_repaint_after(repaint_delay);
        });
    }
}

impl Drop for StandaloneApp {
    fn drop(&mut self) {
        self.state.running.store(false, Ordering::Relaxed);
    }
}

fn main() -> eframe::Result {
    let default_sr = 44100.0_f32;
    let block_size = 512_usize;
    let (track_tx, _initial_track_rx) = RingBuffer::<Arc<DecodedTrack>>::new(8);
    let state = Arc::new(SharedState::new(track_tx));
    let dsp_state = state.clone();
    let (live_prod, mut live_cons) = RingBuffer::<f32>::new(LIVE_RING_CAPACITY);
    let mut live_prod_slot = Some(live_prod);
    let (_, mut file_cons) = RingBuffer::<f32>::new(FILE_RING_CAPACITY);
    let initial_devices = list_input_devices();

    let dsp_thread = thread::spawn(move || {
        let mut active_bands = dsp_state.band_count();
        let mut active_sr = default_sr;
        let mut analyzer = SpectrumAnalyzer::with_band_count(active_sr, active_bands);
        let mut live_stream: Option<LiveInputStream> = None;
        let mut file_runner: Option<FilePlaybackRunner> = None;
        let mut offline_file_pos: usize = 0;
        let mut last_offline_path: Option<PathBuf> = None;
        let mut block = vec![0.0_f32; block_size];
        let mut smoothed_levels = [0.0_f32; MAX_BANDS];
        let mut smoothed_peaks = [0.0_f32; MAX_BANDS];
        let mut phase = 0.0_f32;
        let mut rng_state = 0x1234_5678_u32;

        while dsp_state.running.load(Ordering::Relaxed) {
            let tick_dt = 0.014_f32;
            let mode = dsp_state.mode();
            let desired_bands = dsp_state.band_count();
            let weighting = dsp_state.weighting();
            let auto_gain_enabled = dsp_state.auto_gain.load(Ordering::Relaxed);
            let mut trim = dsp_state.auto_gain_trim();
            if !auto_gain_enabled && (trim - 1.0_f32).abs() > 0.001_f32 {
                trim += (1.0_f32 - trim) * 0.15_f32;
                dsp_state.set_auto_gain_trim(trim);
            }
            let effective_gain = dsp_state.gain() * if auto_gain_enabled { trim } else { 1.0_f32 };

            if desired_bands != active_bands {
                active_bands = desired_bands;
                analyzer.set_band_count(active_sr, active_bands);
            }

            let mut skip_off_analysis = false;

            match mode {
                SignalMode::LiveInput => {
                    if file_runner.is_some() {
                        file_runner = None;
                    }
                    if dsp_state.restart_live_input_flag.swap(false, Ordering::AcqRel) {
                        live_stream = None;
                        while live_cons.pop().is_ok() {}
                    }
                    if live_stream.is_none() {
                        live_stream =
                            try_start_live_input(dsp_state.clone(), &mut live_prod_slot);
                        if let Some(ref ls) = live_stream {
                            if (ls.sample_rate - active_sr).abs() > 1.0 {
                                active_sr = ls.sample_rate;
                                analyzer.set_band_count(active_sr, active_bands);
                            }
                        }
                    }

                    let popped = pop_live_block_lockfree(&mut live_cons, &mut block);
                    if popped > 0 {
                        if auto_gain_enabled {
                            trim = update_auto_gain_trim(&block[..popped], trim);
                            dsp_state.set_auto_gain_trim(trim);
                        }
                        let gain_now =
                            dsp_state.gain() * if auto_gain_enabled { trim } else { 1.0_f32 };
                        for s in &mut block[..popped] {
                            *s *= gain_now;
                        }
                        analyzer.process_block(&block[..popped]);
                    } else {
                        block.fill(0.0);
                        analyzer.process_block(&block);
                    }
                }
                SignalMode::AudioFile => {
                    if live_stream.is_some() {
                        live_stream = None;
                    }

                    let loaded_arc = dsp_state
                        .loaded_track
                        .lock()
                        .ok()
                        .and_then(|g| g.clone());

                    if let Some(track_arc) = loaded_arc {
                        let track_sr = track_arc.sample_rate;
                        if file_runner.is_none() {
                            let (new_tx, new_rx) = RingBuffer::<Arc<DecodedTrack>>::new(8);
                            let (new_fprod, new_fcons) = RingBuffer::<f32>::new(FILE_RING_CAPACITY);
                            dsp_state.set_track_tx(new_tx);
                            file_cons = new_fcons;
                            file_runner = try_start_file_playback_stream(
                                dsp_state.clone(),
                                track_arc.clone(),
                                new_rx,
                                new_fprod,
                            );
                        }

                        if let Some(ref fr) = file_runner {
                            if (fr.sample_rate - active_sr).abs() > 1.0 {
                                active_sr = fr.sample_rate;
                                analyzer.set_band_count(active_sr, active_bands);
                            }
                            let popped = pop_live_block_lockfree(&mut file_cons, &mut block);
                            if popped > 0 {
                                if auto_gain_enabled {
                                    trim = update_auto_gain_trim(&block[..popped], trim);
                                    dsp_state.set_auto_gain_trim(trim);
                                }
                                analyzer.process_block(&block[..popped]);
                            } else {
                                block.fill(0.0);
                                analyzer.process_block(&block);
                            }
                        } else {
                            if (track_sr - active_sr).abs() > 1.0 {
                                active_sr = track_sr;
                                analyzer.set_band_count(active_sr, active_bands);
                            }
                            if last_offline_path.as_ref() != Some(&track_arc.path) {
                                last_offline_path = Some(track_arc.path.clone());
                                offline_file_pos = 0;
                                dsp_state
                                    .file_finished_no_loop
                                    .store(false, Ordering::Relaxed);
                            }
                            if dsp_state.reload_file_flag.swap(false, Ordering::AcqRel) {
                                offline_file_pos = 0;
                                dsp_state
                                    .file_finished_no_loop
                                    .store(false, Ordering::Relaxed);
                            }
                            let paused = dsp_state.file_paused.load(Ordering::Relaxed);
                            let should_loop = dsp_state.file_loop.load(Ordering::Relaxed);
                            if paused {
                                block.fill(0.0);
                            } else {
                                let len = track_arc.samples.len();
                                for sample in &mut block {
                                    if offline_file_pos < len {
                                        *sample = track_arc.samples[offline_file_pos];
                                        offline_file_pos += 1;
                                    } else if should_loop && len > 0 {
                                        offline_file_pos = 0;
                                        *sample = track_arc.samples[offline_file_pos];
                                        offline_file_pos += 1;
                                    } else {
                                        dsp_state
                                            .file_finished_no_loop
                                            .store(true, Ordering::Release);
                                        *sample = 0.0;
                                    }
                                }
                                if auto_gain_enabled {
                                    trim = update_auto_gain_trim(&block, trim);
                                    dsp_state.set_auto_gain_trim(trim);
                                }
                                let gain_now =
                                    dsp_state.gain() * if auto_gain_enabled { trim } else { 1.0_f32 };
                                for sample in &mut block {
                                    *sample *= gain_now;
                                }
                            }
                            analyzer.process_block(&block);
                        }
                    } else {
                        block.fill(0.0);
                        analyzer.process_block(&block);
                    }
                }
                SignalMode::Off => {
                    if live_stream.is_some() {
                        live_stream = None;
                    }
                    if file_runner.is_some() {
                        file_runner = None;
                    }
                    let residual = smoothed_levels.iter().copied().sum::<f32>()
                        + smoothed_peaks.iter().copied().sum::<f32>();
                    if residual <= 1e-6 {
                        skip_off_analysis = true;
                    } else {
                        block.fill(0.0);
                        analyzer.process_block(&block);
                    }
                }
                _ => {
                    if live_stream.is_some() {
                        live_stream = None;
                    }
                    if file_runner.is_some() {
                        file_runner = None;
                    }
                    if (active_sr - default_sr).abs() > 1.0 {
                        active_sr = default_sr;
                        analyzer.set_band_count(active_sr, active_bands);
                    }

                    for sample in &mut block {
                        let raw = match mode {
                            SignalMode::Off | SignalMode::LiveInput | SignalMode::AudioFile => 0.0,
                            SignalMode::Noise => {
                                rng_state = rng_state.wrapping_mul(1664525).wrapping_add(1013904223);
                                let norm = ((rng_state >> 8) as f32) / (16_777_216.0_f32);
                                norm * 2.0 - 1.0
                            }
                            _ => {
                                if let Some(freq) = mode.freq_hz() {
                                    let val = phase.sin();
                                    phase += 2.0 * PI * freq / active_sr;
                                    if phase >= 2.0 * PI {
                                        phase -= 2.0 * PI;
                                    }
                                    val
                                } else {
                                    0.0
                                }
                            }
                        };
                        *sample = raw * effective_gain;
                    }

                    if auto_gain_enabled {
                        trim = update_auto_gain_trim(&block, trim);
                        dsp_state.set_auto_gain_trim(trim);
                    }

                    analyzer.process_block(&block);
                }
            }

            if !skip_off_analysis {
                let count = analyzer.levels.len().min(analyzer.peaks.len()).min(MAX_BANDS);
                let attack_sec = (dsp_state.attack_ms() / 1000.0).max(0.001);
                let release_sec = (dsp_state.release_ms() / 1000.0).max(0.01);
                let alpha_attack = 1.0 - (-tick_dt / attack_sec).exp();
                let alpha_release = 1.0 - (-tick_dt / release_sec).exp();

                let mut out_levels = [0.0_f32; MAX_BANDS];
                let mut out_peaks = [0.0_f32; MAX_BANDS];
                for i in 0..count {
                    let w = weighting.band_gain_linear(i, count);
                    let target_lvl = (analyzer.levels[i] * w).max(0.0);
                    let coeff = if target_lvl >= smoothed_levels[i] {
                        alpha_attack
                    } else {
                        alpha_release
                    };
                    smoothed_levels[i] += (target_lvl - smoothed_levels[i]) * coeff;

                    let target_pk = (analyzer.peaks[i] * w).max(smoothed_levels[i]);
                    smoothed_peaks[i] = smoothed_peaks[i].max(target_pk);
                    out_levels[i] = smoothed_levels[i];
                    out_peaks[i] = smoothed_peaks[i];
                }

                dsp_state.store_meters(&out_levels[..count], &out_peaks[..count], tick_dt);
            }

            let sleep_ms = if skip_off_analysis { 25 } else { 14 };
            thread::sleep(Duration::from_millis(sleep_ms));
        }
    });

    // Attach decoded RGBA `egui::IconData` here via `ViewportBuilder::with_icon(...)`
    // once an image/ICNS decoder is wired into the standalone crate.
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([980.0, 520.0])
            .with_min_inner_size([820.0, 420.0]),
        ..Default::default()
    };

    let result = eframe::run_native(
        "BandScope",
        options,
        Box::new(move |_cc| {
            Ok(Box::new(StandaloneApp {
                state,
                scrub_drag_norm: None,
                input_devices: initial_devices,
                show_ballistics_panel: false,
                applied_compact_style: None,
            }))
        }),
    );

    let _ = dsp_thread.join();
    result
}