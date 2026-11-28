use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use retrowave_audio_io::{create_audio_ring, Consumer, Producer};
use retrowave_dsp::AudioAnalyzer;
use std::time::{Duration, Instant};
use slint::{Timer, TimerMode};

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    println!("Booting KITT Voice Box...");

    let (mut prod, mut cons) = create_audio_ring();
    let host = cpal::default_host();
    let device = host.default_input_device().expect("No microphone found");
    let config = device.default_input_config().unwrap();
    let sample_format = config.sample_format();
    let sample_rate = config.sample_rate().0 as f32;
    let stream_config: cpal::StreamConfig = config.into();

    let mut analyzer = AudioAnalyzer::new(sample_rate);

    let stream = match sample_format {
        cpal::SampleFormat::F32 => device.build_input_stream(
            &stream_config,
            move |data: &[f32], _: &cpal::InputCallbackInfo| {
                prod.push_slice(data);
            },
            |err| eprintln!("Stream error: {}", err),
            None,
        ).unwrap(),
        _ => panic!("Unsupported sample format"),
    };
    stream.play().unwrap();

    let ui = MainWindow::new()?;
    
    // We removed the window styling API calls because they changed in Slint 1.19.
    // The window will render as a normal macOS window.
    
    let ui_handle = ui.as_weak();
    
    let mut last_audio_time = Instant::now();
    let mut sweep_phase = 0.0f32;
    
    // LFO (Low Frequency Oscillator) state for the voice modulator effect
    let mut lfo_phase = 0.0f32;

    let timer = Timer::default();
    timer.start(
        TimerMode::Repeated,
        Duration::from_millis(16), // ~60 FPS
        move || {
            let mut buffer = [0.0f32; 1024];
            let read_count = cons.pop_slice(&mut buffer);
            
            // Advance the thinking sweep
            sweep_phase = (sweep_phase + 0.015) % 2.0; 
            
            // Advance the voice LFO (approx 2 Hz)
            lfo_phase = (lfo_phase + 0.002) % 1.0;
            let lfo = (lfo_phase * std::f32::consts::PI * 2.0).sin() * 0.5 + 0.5; // 0.0 to 1.0

            if read_count > 0 {
                let (bass, mid, treble) = analyzer.process_block(&buffer[..read_count]);
                
                if bass > 0.01 || mid > 0.01 || treble > 0.01 {
                    last_audio_time = Instant::now();
                }

                if let Some(ui) = ui_handle.upgrade() {
                    let idle_time = last_audio_time.elapsed().as_secs_f32();
                    
                    if idle_time > 2.0 {
                        ui.set_is_thinking(true);
                        let ping_pong = if sweep_phase < 1.0 { sweep_phase } else { 2.0 - sweep_phase };
                        ui.set_sweep_phase(ping_pong);
                    } else {
                        ui.set_is_thinking(false);
                        
                        // KITT Voice Modulator Effect:
                        // We multiply the raw audio by an LFO to make it look like a synthetic voice.
                        // We also use a hard curve (powf) to make it snap on/off digitally.
                        let bass_vis = (bass * 15.0 * (0.8 + (lfo * 0.4))).powf(0.8).min(1.0);
                        let mid_vis = (mid * 15.0 * (0.8 + (lfo * 0.4))).powf(0.8).min(1.0);
                        let high_vis = (treble * 15.0 * (0.8 + (lfo * 0.4))).powf(0.8).min(1.0);

                        ui.set_bass_level(bass_vis);
                        ui.set_mid_level(mid_vis);
                        ui.set_high_level(high_vis);
                    }
                }
            }
        },
    );

    ui.run()
}