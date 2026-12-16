//! The cable backend end to end, through a real virtual audio cable (VB-CABLE): a microphone
//! heard by ffmpeg recording the cable's capture half as any app would, and a speaker
//! recording what another WASAPI client plays into the cable's render half.
//!
//! Needs VB-CABLE installed (and ffmpeg on PATH for the microphone); each test is skipped,
//! saying so, without them. The tests take the cable one at a time.
#![cfg(windows)]

use agent_hardware_core::{
    Backend, CardSpec, Device, DeviceKind, DisplayMode, ErrorCode, GamepadModel, KeySpec, Player,
    PlugSpec, Sound, Via, VideoFormat, SAMPLE_RATE,
};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CAPTURE: &str = "CABLE Output (VB-Audio Virtual Cable)";
const RENDER: &str = "CABLE Input (VB-Audio Virtual Cable)";
/// VB-CABLE's second render half, wired to the same output.
const RENDER_16CH: &str = "CABLE In 16ch (VB-Audio Virtual Cable)";

/// One cable, so one test on it at a time.
static CABLE: Mutex<()> = Mutex::new(());

/// The cable backend, or `None` (and a note) on a machine with no cable installed.
fn backend() -> Option<(tokio::runtime::Runtime, Box<dyn Backend>)> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let backend = agent_hardware_windows::backends(rt.handle().clone())
        .into_iter()
        .find(|b| b.via() == Via::Cable)
        .expect("a cable backend");
    let status = backend.status();
    if !status.available {
        eprintln!("skipped: no virtual audio cable: {status:?}");
        return None;
    }
    Some((rt, backend))
}

fn have_ffmpeg() -> bool {
    let found = std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok();
    if !found {
        eprintln!("skipped: ffmpeg is not on PATH");
    }
    found
}

fn spec(kind: DeviceKind, id: &str) -> PlugSpec {
    PlugSpec {
        id: id.into(),
        kind,
        name: format!("agent-hardware {}", kind.name()),
        vendor_id: 0x1209,
        product_id: 0x0001,
        serial: format!("test-{id}"),
        video: VideoFormat::default(),
        disk: None,
        key: KeySpec::default(),
        card: CardSpec::default(),
        display: DisplayMode::default(),
        model: GamepadModel::Generic,
        absolute: false,
        battery: false,
        ports: 1,
        scanner: false,
        network: agent_hardware_core::NetworkSpec::default(),
    }
}

fn played_ms(mic: &dyn Device) -> u64 {
    mic.observed()["clip"]["played_ms"].as_u64().unwrap()
}

/// A canonical WAV's first channel and its sample rate.
fn wav_channel0(bytes: &[u8]) -> (Vec<i16>, u32) {
    assert_eq!(&bytes[0..4], b"RIFF");
    let (mut at, mut channels, mut rate) = (12, 0usize, 0u32);
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let len = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &bytes[at + 8..(at + 8 + len).min(bytes.len())];
        if id == b"fmt " {
            assert_eq!(u16::from_le_bytes([body[14], body[15]]), 16, "16-bit PCM");
            channels = u16::from_le_bytes([body[2], body[3]]) as usize;
            rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
        } else if id == b"data" {
            let samples = body
                .chunks_exact(2 * channels)
                .map(|f| i16::from_le_bytes([f[0], f[1]]))
                .collect();
            return (samples, rate);
        }
        at += 8 + len + (len & 1);
    }
    panic!("no data chunk");
}

/// Frequency from rising zero crossings, and RMS level in dBFS.
fn pitch_and_level(samples: &[i16], rate: u32) -> (f64, f64) {
    let rising = samples.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
    let hz = rising as f64 * rate as f64 / samples.len() as f64;
    let rms =
        (samples.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / samples.len() as f64).sqrt();
    (hz, 20.0 * (rms / i16::MAX as f64).log10())
}

#[test]
fn a_microphone_plays_only_while_an_app_records_the_cable() {
    if !have_ffmpeg() {
        return;
    }
    let _one = CABLE.lock().unwrap_or_else(|e| e.into_inner());
    let Some((_rt, backend)) = backend() else {
        return;
    };
    let mic = backend
        .plug(&spec(DeviceKind::Microphone, "mic1"))
        .expect("plug a microphone");
    assert_eq!(mic.details()["select"], CAPTURE);

    // A 20 s clip of a 440 Hz tone, so `get` reports its progress.
    let mut samples = vec![0i16; SAMPLE_RATE as usize * 20];
    Player::new(Sound::Tone { hz: 440.0 }).fill(&mut samples);
    mic.audio().unwrap().play(Sound::Clip {
        samples: Arc::new(samples),
        name: "tone.wav".into(),
        looped: false,
    });

    std::thread::sleep(Duration::from_secs(1));
    let idle = mic.observed();
    assert_eq!(idle["streaming"], false, "{idle}");
    assert_eq!(
        played_ms(&*mic),
        0,
        "nothing records yet, so the clip waits: {idle}"
    );

    let out = std::env::temp_dir().join(format!(
        "agent-hardware-cable-mic-{}.wav",
        std::process::id()
    ));
    let ffmpeg = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "dshow",
            "-i",
            &format!("audio={CAPTURE}"),
            "-t",
            "2",
        ])
        .arg(&out)
        .status()
        .expect("ffmpeg on PATH");
    assert!(ffmpeg.success());
    let after = played_ms(&*mic);
    std::thread::sleep(Duration::from_secs(1));
    let later = mic.observed();
    eprintln!("after ffmpeg: played {after} ms; a second later: {later}");
    assert!(
        (1800..=4000).contains(&after),
        "the clip played while ffmpeg recorded 2 s: {after} ms"
    );
    assert_eq!(later["streaming"], false, "{later}");
    assert!(
        played_ms(&*mic) - after < 100,
        "the clip stopped with the recording: {later}"
    );

    let (heard, rate) = wav_channel0(&std::fs::read(&out).unwrap());
    let _ = std::fs::remove_file(&out);
    // Skip the first half second: the device opening, and the queue of silence before the
    // clip started.
    let tail = &heard[rate as usize / 2..];
    let (hz, level) = pitch_and_level(tail, rate);
    eprintln!(
        "ffmpeg heard {hz:.1} Hz at {level:.1} dBFS ({} samples at {rate} Hz)",
        heard.len()
    );
    assert!((hz - 440.0).abs() < 5.0, "pitch {hz}");
    // The tone is -15 dBFS RMS; the cable's two endpoint volumes may lower it.
    assert!(level > -40.0, "level {level}");

    mic.unplug().unwrap();
}

/// Play a tone into the cable's render half from this process, as an app does: a plain
/// shared-mode WASAPI stream, timer-driven.
fn play_into_cable(endpoint: &str, hz: f64, duration: Duration) {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::*;
    // SAFETY: test-only COM calls on live interfaces, on this thread's own apartment.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
        let all = enumerator
            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
            .unwrap();
        let device = (0..all.GetCount().unwrap())
            .map(|i| all.Item(i).unwrap())
            .find(|d| {
                d.OpenPropertyStore(STGM_READ)
                    .unwrap()
                    .GetValue(&PKEY_Device_FriendlyName)
                    .unwrap()
                    .to_string()
                    == endpoint
            })
            .expect("the cable's render half");
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).unwrap();
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client
            .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)
            .unwrap();
        let size = client.GetBufferSize().unwrap();
        let render: IAudioRenderClient = client.GetService().unwrap();
        let total = (duration.as_secs_f64() * SAMPLE_RATE as f64) as u64;
        let mut written = 0u64;
        let write = |frames: u32, written: &mut u64| {
            if frames == 0 {
                return;
            }
            let data = render.GetBuffer(frames).unwrap() as *mut i16;
            let out = std::slice::from_raw_parts_mut(data, frames as usize * 2);
            for (i, f) in out.chunks_exact_mut(2).enumerate() {
                let t = (*written + i as u64) as f64 / SAMPLE_RATE as f64;
                let v = (0.25 * i16::MAX as f64 * (t * hz * std::f64::consts::TAU).sin()).round()
                    as i16;
                f.fill(v);
            }
            render.ReleaseBuffer(frames, 0).unwrap();
            *written += frames as u64;
        };
        let first = (size as u64).min(total) as u32;
        write(first, &mut written);
        client.Start().unwrap();
        while written < total {
            std::thread::sleep(Duration::from_millis(10));
            let room = size - client.GetCurrentPadding().unwrap();
            write((room as u64).min(total - written) as u32, &mut written);
        }
        // Drain, as a player does before it stops.
        while client.GetCurrentPadding().unwrap() > 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        client.Stop().unwrap();
    }
}

#[test]
fn a_speaker_records_only_what_apps_play_into_the_cable() {
    let _one = CABLE.lock().unwrap_or_else(|e| e.into_inner());
    let Some((_rt, backend)) = backend() else {
        return;
    };
    let spk = backend
        .plug(&spec(DeviceKind::Speaker, "spk1"))
        .expect("plug a speaker");
    assert_eq!(spk.details()["select"], RENDER);
    let recorder = spk.recorder().unwrap();
    recorder.start();

    // A second of nobody playing: none of it is recorded.
    std::thread::sleep(Duration::from_secs(1));
    let idle = spk.observed();
    assert_eq!(idle["streaming"], false, "{idle}");
    assert_eq!(idle["recording"]["ms"], 0, "{idle}");

    let started = Instant::now();
    let player =
        std::thread::spawn(|| play_into_cable(RENDER, 1000.0, Duration::from_millis(1500)));
    std::thread::sleep(Duration::from_millis(700));
    let during: Value = spk.observed();
    player.join().unwrap();
    eprintln!(
        "played for {:?}; while playing: {during}",
        started.elapsed()
    );
    assert_eq!(during["streaming"], true, "{during}");

    // A second of silence after: not recorded either.
    std::thread::sleep(Duration::from_secs(1));
    let recording = recorder.stop().expect("a recording");
    let summary = recording.summary();
    if let Ok(path) = std::env::var("CABLE_TEST_WAV") {
        std::fs::write(path, recording.wav()).unwrap();
    }
    let left: Vec<i16> = recording.samples.chunks_exact(2).map(|f| f[0]).collect();
    // The recording starts at the sound, not at the cable's delay before it.
    let lead = left
        .iter()
        .position(|&v| v.unsigned_abs() > 33)
        .unwrap_or(left.len());
    // VB-CABLE's two halves run on separate clocks, and the cable resynchronizes them by
    // dropping or padding a few milliseconds now and then (most as a stream starts or
    // stops), so the pitch is the median of 50 ms windows' and the level the whole's.
    let mut windows: Vec<f64> = left
        .chunks_exact(SAMPLE_RATE as usize / 20)
        .map(|w| pitch_and_level(w, SAMPLE_RATE).0)
        .collect();
    windows.sort_by(f64::total_cmp);
    let hz = windows[windows.len() / 2];
    let level = pitch_and_level(&left, SAMPLE_RATE).1;
    eprintln!("recorded {summary:?}; {lead} quiet frames lead; {hz:.1} Hz at {level:.1} dBFS");
    assert!(
        (1350..=1600).contains(&summary.duration_ms),
        "1.5 s played, none of the silence around it: {} ms",
        summary.duration_ms
    );
    assert!(
        lead < 48,
        "the sound starts the recording: {lead} quiet frames first"
    );
    // Rising zero crossings in 50 ms resolve the pitch to 20 Hz, so one crossing either way.
    assert!((hz - 1000.0).abs() <= 20.0, "pitch {hz}");
    assert!(!summary.silent && level > -40.0, "level {level}");

    spk.unplug().unwrap();
}

#[test]
fn a_speaker_hears_apps_on_every_render_half() {
    let _one = CABLE.lock().unwrap_or_else(|e| e.into_inner());
    let Some((_rt, backend)) = backend() else {
        return;
    };
    let spk = backend
        .plug(&spec(DeviceKind::Speaker, "spk1"))
        .expect("plug a speaker");
    let recorder = spk.recorder().unwrap();
    recorder.start();
    play_into_cable(RENDER_16CH, 500.0, Duration::from_millis(600));
    std::thread::sleep(Duration::from_millis(500));
    let summary = recorder.stop().unwrap().summary();
    eprintln!("16ch: {summary:?}");
    assert!(
        !summary.silent && (450..=700).contains(&summary.duration_ms),
        "{summary:?}"
    );
    spk.unplug().unwrap();
}

#[test]
fn one_cable_carries_one_device() {
    let _one = CABLE.lock().unwrap_or_else(|e| e.into_inner());
    let Some((_rt, backend)) = backend() else {
        return;
    };
    let mic = backend
        .plug(&spec(DeviceKind::Microphone, "mic1"))
        .expect("plug a microphone");
    // This machine has one cable (VB-CABLE, with its 16-channel input on the same output).
    let busy = backend
        .plug(&spec(DeviceKind::Speaker, "spk1"))
        .err()
        .expect("no second device on the cable");
    assert_eq!(busy.code, ErrorCode::BackendUnavailable);
    assert!(busy.fix.is_some());
    mic.unplug().unwrap();
    // Unplugging frees it.
    let spk = backend
        .plug(&spec(DeviceKind::Speaker, "spk1"))
        .expect("the cable is free again");
    spk.unplug().unwrap();
}

/// Not a check: plays 1.5 s of 1 kHz into the cable's render half from its own process, for
/// trying a speaker through the CLI (`cargo test -p agent-hardware-windows --test cable --
/// --ignored tone_into_the_cable`). `AGENT_HARDWARE_RENDER` names another output endpoint
/// instead, such as a USB speaker's ("Speakers (Speaker)").
#[test]
#[ignore]
fn tone_into_the_cable() {
    let endpoint = std::env::var("AGENT_HARDWARE_RENDER").unwrap_or_else(|_| RENDER.to_string());
    play_into_cable(&endpoint, 1000.0, Duration::from_millis(1500));
}
