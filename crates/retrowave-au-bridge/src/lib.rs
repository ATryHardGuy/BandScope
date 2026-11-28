use retrowave_dsp::{BandCount, SpectrumAnalyzer};
use std::slice;

pub struct AuAnalyzerHandle {
    analyzer: SpectrumAnalyzer,
    sample_rate: f32,
    band_count: BandCount,
    mono_scratch: Vec<f32>,
}

fn count_to_band_count(bands: u32) -> BandCount {
    match bands {
        5 => BandCount::Five,
        12 => BandCount::Twelve,
        _ => BandCount::Eight,
    }
}

#[no_mangle]
pub extern "C" fn kitt_au_create(sample_rate: f32, bands: u32) -> *mut AuAnalyzerHandle {
    let sr = if sample_rate > 0.0 && sample_rate.is_finite() {
        sample_rate
    } else {
        44100.0
    };
    let bc = count_to_band_count(bands);
    let handle = Box::new(AuAnalyzerHandle {
        analyzer: SpectrumAnalyzer::with_band_count(sr, bc),
        sample_rate: sr,
        band_count: bc,
        mono_scratch: Vec::with_capacity(2048),
    });
    Box::into_raw(handle)
}

/// # Safety
/// `handle` must be a valid pointer returned by `kitt_au_create` and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn kitt_au_destroy(handle: *mut AuAnalyzerHandle) {
    if !handle.is_null() {
        drop(Box::from_raw(handle));
    }
}

/// # Safety
/// `handle` must point to a live `AuAnalyzerHandle`.
#[no_mangle]
pub unsafe extern "C" fn kitt_au_configure(handle: *mut AuAnalyzerHandle, sample_rate: f32, bands: u32) {
    if handle.is_null() {
        return;
    }
    let h = &mut *handle;
    let sr = if sample_rate > 0.0 && sample_rate.is_finite() {
        sample_rate
    } else {
        h.sample_rate
    };
    let bc = count_to_band_count(bands);
    if (sr - h.sample_rate).abs() > 1.0 || bc != h.band_count {
        h.sample_rate = sr;
        h.band_count = bc;
        h.analyzer.set_band_count(sr, bc);
    }
}

/// Processes non-interleaved left/right channel pointers (stereo or mono if `right` is null).
/// Avoids heap allocations during normal rendering once capacity is reached.
///
/// # Safety
/// `handle` must be valid, and `left` (and `right` if non-null) must point to at least `frames` `f32` samples.
#[no_mangle]
pub unsafe extern "C" fn kitt_au_process_stereo(
    handle: *mut AuAnalyzerHandle,
    left: *const f32,
    right: *const f32,
    frames: usize,
) {
    if handle.is_null() || left.is_null() || frames == 0 {
        return;
    }
    let h = &mut *handle;
    let l_slice = slice::from_raw_parts(left, frames);
    let r_slice = if !right.is_null() {
        Some(slice::from_raw_parts(right, frames))
    } else {
        None
    };

    if h.mono_scratch.capacity() < frames {
        h.mono_scratch.resize(frames, 0.0);
    }
    h.mono_scratch.truncate(0);

    for i in 0..frames {
        let l = if l_slice[i].is_finite() { l_slice[i] } else { 0.0 };
        let mono = match r_slice {
            Some(r_s) => {
                let r = if r_s[i].is_finite() { r_s[i] } else { 0.0 };
                (l + r) * 0.5
            }
            None => l,
        };
        h.mono_scratch.push(mono);
    }

    h.analyzer.process_block(&h.mono_scratch);
}

/// Copies normalized meter values (`-48.0` to `0.0` dBFS) into `out_levels` and `out_peaks`.
/// Returns the number of bands written.
///
/// # Safety
/// `handle` must be valid; `out_levels` and `out_peaks` must each point to at least `max_bands` `f32` elements.
#[no_mangle]
pub unsafe extern "C" fn kitt_au_read_norm_meters(
    handle: *const AuAnalyzerHandle,
    out_levels: *mut f32,
    out_peaks: *mut f32,
    max_bands: usize,
) -> usize {
    if handle.is_null() || out_levels.is_null() || out_peaks.is_null() || max_bands == 0 {
        return 0;
    }
    let h = &*handle;
    let n = h.analyzer.levels.len().min(h.analyzer.peaks.len()).min(max_bands);
    let lvl_out = slice::from_raw_parts_mut(out_levels, n);
    let pk_out = slice::from_raw_parts_mut(out_peaks, n);

    for i in 0..n {
        lvl_out[i] = SpectrumAnalyzer::level_to_norm_db(h.analyzer.levels[i], -48.0, 0.0);
        pk_out[i] = SpectrumAnalyzer::level_to_norm_db(h.analyzer.peaks[i], -48.0, 0.0);
    }
    n
}